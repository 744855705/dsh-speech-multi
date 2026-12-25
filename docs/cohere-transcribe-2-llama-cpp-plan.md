# Cohere Transcribe 2.0（llama.cpp v1.2.0）多精度 Provider 接入规划

> 状态：T01–T03 已完成代码接入、实机三精度验收与文档收口；Release `cohere-v1` 上传与 T04 线上验收按组流程另行推进  
> 日期：2026-12-25  
> 工作区：`/home/yanhongbin/dsh-plugin/dsh-speech-multi`

---

## 1. 需求目标与已拍板决策

1. **新增本地模型家族**：接入 **Cohere Transcribe 2.0**（Apache-2.0，支持 14 种语言含 `auto`/`zh`/`en` 自动检测），使 DSH 插件与三端系统语音输入法（Linux / Windows / macOS）共用同一常驻推理后端。
2. **按精度拆分独立 Provider**：不同量化精度注册为各自独立的 Provider，由显存容量（`requiredBytes`）与硬件能力（`integerDotProduct`）自动门控，以适配高/中/低不同性能机器。
3. **推理后端路线（已确认：路线 B）**：
   - 升级当前工程固定的 `llama.cpp` 运行时：**`llama.cpp-1.1.0.zip` → `llama.cpp-1.2.0.zip`**（上游 `ggml-org/llama.cpp` 通过 PR #34034 在 `v1.2.0` 正式加入 Cohere Transcribe 2.0 的 `mtmd` 支持）。
   - **重要格式前置说明**：用户桌面目录 `/home/yanhongbin/桌面/cohere-transcribe-2.0-GGUF/` 现有的 4 个文件（`general.architecture = cohere-transcribe-v2`，来自 `cstr/cohere-transcribe-2.0-GGUF`）是 **CrispASR 单文件格式**（无 `mmproj`），**与 `llama.cpp v1.2.0` 的 `model + mmproj` 双文件格式不兼容，不能直接加载**。实施阶段需从官方/上游 `ggml-org/cohere-transcribe-2.0-GGUF`（或基于 `CohereLabs/cohere-transcribe-2.0` 使用 `llama.cpp v1.2.0` 转换脚本）获取/生成 `llama.cpp` 专用的 `model.gguf + mmproj.gguf` 文件对。
4. **GitHub Release 托管策略（已确认）**：
   - 新建独立 Release tag：**`cohere-v1`**（与现有 `models-v1`、`models-v2`、`mimo-v1` 并列，不污染历史 Release）。
   - 同一 Release 下托管：4 个精度模型的 `.tar.zst`（超 1.8 GiB 自动分片为 `.part1`/`.part2`…）以及升级后的 `llama.cpp-1.2.0.zip`。
   - 下载链接通过 `runtime/assets.json` 的 `"release": "cohere-v1"` 字段与 `src/runtime/assets.ts` 的 `assetUrl()` 自动拼接为：
     `https://github.com/744855705/dsh-speech-multi/releases/download/cohere-v1/<filename>`。

---

## 2. Provider 矩阵与架构设计

### 2.1 Provider 命名与规格规划

沿用 `src/gpu/spec.ts` 现有 `multi-gpu-*` 命名体系与 `GPU_MODELS` 降序排列规则（高精度在前、低精度在后），新增 4 个 Cohere Transcribe 2.0 GPU Provider：

| Provider ID | 显示名称（Label） | 量化精度（`quant`） | 压缩包名（`archive`） | 是否要求 `integerDotProduct` | 适用机器定位 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `multi-gpu-cohere2-bf16` | `Cohere Transcribe 2.0 BF16 (GPU)` | `bf16` | `cohere-transcribe-2-bf16.tar.zst` | 否 | 大显存旗舰卡 / 无损基准 |
| `multi-gpu-cohere2-q8` | `Cohere Transcribe 2.0 Q8_0 (GPU)` | `q8_0` | `cohere-transcribe-2-q8_0.tar.zst` | 是 | 中高配独显（精度近似无损） |
| `multi-gpu-cohere2-q6` | `Cohere Transcribe 2.0 Q6_K (GPU)` | `q6_k` | `cohere-transcribe-2-q6_k.tar.zst` | 是 | 主流显存机器（体积与精度均衡） |
| `multi-gpu-cohere2-q4` | `Cohere Transcribe 2.0 Q4_K_M (GPU)` | `q4_k_m` | `cohere-transcribe-2-q4_k_m.tar.zst` | 是 | 低显存 / 轻量机器 |

> 说明：
> - 若上游 `ggml-org/cohere-transcribe-2.0-GGUF` 的无损权重为 `F16` 而非 `BF16`，则最高精度同步调整为 `f16`（`supports()` 同样豁免 `integerDotProduct` 检查）；具体文件名以阶段 1 拉取/转换产物为准。
> - `requiredBytes`、`expectedMemoryBytes`、`recommendedDiskBytes` 在本机实测 212 s 专业术语录音样本与 300 s 上限峰值后填入真实测量值，不凭下载体积拍脑袋估算。
> - 4 个 Provider 的 `languages` 声明对齐 Cohere Transcribe 2.0 原生支持的 14 种语言 + 自动检测：`['auto', 'ar', 'de', 'el', 'en', 'es', 'fr', 'it', 'ja', 'ko', 'nl', 'pl', 'pt', 'vi', 'zh']`。

### 2.2 `GpuModelSpec` 协议扩展（关键设计点）

当前 `src/gpu/server.ts` 与 `src/gpu/run.ts` 仅针对 **Qwen3-ASR** 硬编码了推理协议：
- **Qwen3-ASR**：
  - 常驻服务（`LlamaServer`）：调用 `POST /completion`，通过 `audioPrompt(marker, hotwords)` 拼装 `<|im_start|>system ... <|im_start|>user\n<marker>...`，支持热词注入；
  - 批处理回退（`llama-mtmd-cli`）：传 `-p '转写这段音频。'`，输出经 `sanitize()` 剥离 `language Chinese<asr_text>`。
- **Cohere Transcribe 2.0（`llama.cpp v1.2.0`）**：
  - 属于 encoder-decoder ASR 架构，**不能套用 Qwen3 的 `<|im_start|>` 对话模板**；
  - 常驻服务（`LlamaServer`）：走 `llama-server` 的 OpenAI 兼容端点 **`POST /v1/audio/transcriptions`**（`multipart/form-data`，携带 `file` WAV、`language`（`auto` 时省略或留空触发自动检测）、`response_format=json`）；
  - 启动校验：`/props` 仍可探活，但不能强制要求 Qwen3 专用的 `media_marker` 才能就绪（或按 `protocol` 区分是否必须读取 `media_marker`）；
  - 批处理回退（`llama-mtmd-cli`）：按 `llama.cpp v1.2.0` 实测支持的 CLI 参数调用（不带 Qwen3 中文对话 prompt），并在 `run.ts` 按模型协议分支拼装参数；
  - 热词与健康校验：Cohere Transcribe 2.0 端点不接受 Qwen3 式 system prompt 热词（文档与代码明确声明）；输出统一经过 `checkTranscript()`（拦截空输出、控制符泄漏、严重复读）和 `trimShortTrailingMarks()`。

因此建议在 `src/gpu/spec.ts` 中为 `GpuModelSpec` 引入显式建模字段，而非在调用处用 `id.includes('cohere')` 判断：
- `export type GpuQuant = 'bf16' | 'f16' | 'q8_0' | 'q6_k' | 'q4_k_m'`
- `export type GpuInferenceProtocol = 'qwen3-completion' | 'openai-transcription'`
- `GpuModelSpec` 新增：
  - `readonly protocol: GpuInferenceProtocol`（Qwen3 设为 `'qwen3-completion'`，Cohere 设为 `'openai-transcription'`）
  - `readonly languages: readonly string[]`（移除 `gpuProviderInfo` 与 `catalog.ts` 中写死的 `['auto', 'zh', 'en']`，改由 spec 驱动）
  - `readonly supportsHotwords: boolean`

---

## 3. 1.8 GiB 分卷打包与 GitHub Release 准备方案

严格复刻 `runtime/assets.json` 与 `src/runtime/prepare.ts` 的现有分片重装机制：

1. **分片大小常量**：**`1887436800` bytes（1800 MiB ≈ 1.76 GiB / 1.887 GB）**，与现有 `qwen3-asr-1.7b-*` 和 `mimo-v2.5-asr-*` 的 `.part1` 字节数完全一致，确保低于 GitHub Release 单文件 2 GiB 上限。
2. **打包流程（每个精度模型）**：
   - 将该精度对应的 `model.gguf` 与 `mmproj.gguf`（扁平置于包根目录，无多余子目录，与 `resolveGpuFiles()` 的 `extractTarZst(cached, root)` 预期一致）打为 `<archive>.tar.zst`；
   - 计算整包 `sha256` 与精确 `bytes`；
   - 若整包 `bytes > 1887436800`：按 `1887436800` bytes 顺序切分为 `<archive>.tar.zst.part1`、`.part2`、…，逐片计算 `sha256` 与 `bytes`，并在 `runtime/assets.json` 写入 `parts` 数组；
   - 若整包 `bytes <= 1887436800`：直接单文件发布，不写 `parts`。
3. **引擎源码包**：
   - 下载/打包官方 `ggml-org/llama.cpp` `v1.2.0` 源码为 `llama.cpp-1.2.0.zip`（确保顶层只有一个含 `CMakeLists.txt` 的目录，满足 `adoptSource()` 要求）；
   - 计算 `sha256` 与 `bytes`，同样托管在 `cohere-v1` Release。
4. **本地待上传交付目录与实际分卷产物（Release `cohere-v1`：正在上传中）**：
   - 本地交付目录：`/home/yanhongbin/桌面/cohere-v1-release/`（不进入 git 仓库，仅含需上传到 GitHub Release **`cohere-v1`** 的 7 个最终文件）。
   - **实际打包与分割方式**：
     - 归档格式：使用 `tar --format=ustar -C <src> -cf - <modelFile> <mmprojFile> | zstd -T0 -3` 将 `model.gguf` 与 `mmproj.gguf` 扁平打包至归档根目录（无子目录），确保与 `src/runtime/tar.ts` 的 `extractTarZst()` 完全兼容；
     - 分片规则：对总字节数超过 `1887436800` bytes（1800 MiB）的 `.tar.zst` 按 `1887436800` bytes 顺序切分为 `.part1`、`.part2`（1-indexed），并校验整包与各分片 `sha256`；`Q4_K_M` 复用 `mmproj-cohere-transcribe-2.0-Q8_0.gguf`（本次源目录共准备 `BF16`、`Q8_0`、`Q4_K_M` 三档模型，未包含 `Q6_K`）；
     - 客户端重组：下载时由 `src/runtime/prepare.ts` 的 `joinParts()` 按顺序拼接各分片并校验整包 `sha256` 与 `bytes`。
   - **Release `cohere-v1`（状态：正在上传中）资产清单**：

| 资产 / 分片文件名 | `bytes` | `sha256` | 整包信息（`runtime/assets.json` 用） |
| :--- | :--- | :--- | :--- |
| `llama.cpp-1.2.0.zip` | `44050669` | `83a43532ffdcd7558339159a0428a56aef928fab89f31bb39e0b04a11db6b84a` | 单文件直传 |
| `cohere-transcribe-2-bf16.tar.zst.part1` | `1887436800` | `efe5cf5c97232b25a2b6dd77d23ffc9e907b54c293a234c36b56e29890c7cf74` | 整包 `3326895633` B，sha256 `929d5d0934deb5000bdaa33cf164c18282c3a943b56c7e1d97fa556b2c4829e8` |
| `cohere-transcribe-2-bf16.tar.zst.part2` | `1439458833` | `5461aa3aadd0f714f38ebc35700014bef1388ef590702627dc78e27da52e27f9` | 同上 |
| `cohere-transcribe-2-q8_0.tar.zst.part1` | `1887436800` | `00bd722c8c58d29add69fbfd795730b5c6c15c22f9f25703b616f325488db84f` | 整包 `2178748810` B，sha256 `6ebcda5e59289f0c6a47f465bf0d09097fb3cb0e62f93b4fdc6175074a591f43` |
| `cohere-transcribe-2-q8_0.tar.zst.part2` | `291312010` | `d16c56f9a92fd199d35b174a04e1394ea33a9784d52c3ca6fedbde3442397954` | 同上 |
| `cohere-transcribe-2-q4_k_m.tar.zst.part1` | `1887436800` | `ab5329a201916ba765e3fdaa48872c351f8918a92fb17410cb5f568c34bd4d59` | 整包 `2116914452` B，sha256 `63980c0ee7dd4e01730ee18feacf698269895424756e9471e1fa9d7e53e6ef38` |
| `cohere-transcribe-2-q4_k_m.tar.zst.part2` | `229477652` | `1943b780930affb85053d4469da7efb6d5fc9d2cbdd7215e6b3693cd8556a4a4` | 同上 |

   - 待你完成 `cohere-v1` Release 上传后，再将上述数值写入 `runtime/assets.json` 即可。

---

## 4. 代码改动文件清单

### 4.1 运行时与构建（`llama.cpp` 1.1.0 → 1.2.0）
- [src/gpu/build.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/build.ts)
  - `LLAMA_SOURCE_ARCHIVE`：`llama.cpp-1.1.0.zip` → `llama.cpp-1.2.0.zip`
  - 验证 `v1.2.0` 的 CMake 目标名（`llama-server`、`llama-mtmd-cli`）与各平台后端编译参数无破坏性变更；旧 `llama.cpp-1.1.0` 与 `build-1.1.0-*` 会在新版本编译成功后由 `discardOtherVersions()` 自动清理。

### 4.2 模型规格、推理服务与 Provider
- [src/gpu/spec.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/spec.ts)
  - 扩展 `GpuQuant`、`GpuInferenceProtocol`、`GpuModelSpec`（增加 `protocol`、`languages`、`supportsHotwords`）。
  - 更新 `supports()`：`bf16` 与 `f16` 均豁免 `integerDotProduct` 要求，其余量化精度按设备能力门控。
  - 在 `GPU_MODELS` 中追加 4 个 Cohere Transcribe 2.0 规格（保持或明确按模型族+精度排序，并同步审查 `tests/gpu.spec.ts` 中对 `GPU_MODELS` 排序/长度的断言）。
- [src/gpu/server.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/server.ts)
  - `ServerOptions` 增加 `protocol: GpuInferenceProtocol`。
  - `LlamaServer.spawn()`：仅在 `protocol === 'qwen3-completion'` 时强制检查 `/props` 的 `media_marker`；`openai-transcription` 模式通过 `/health` 200 即就绪。
  - `LlamaServer.transcribe()`：支持接收 `language`；当 `protocol === 'openai-transcription'` 时，向 `/v1/audio/transcriptions` 发送 `FormData`（WAV + `language` + `response_format=json`）并解析 `{ text }`。
  - `LlamaServer.ping()`：`openai-transcription` 模式下改用轻量 `/health` 探活（避免向 encoder-decoder ASR 模型发纯文本 `/completion` 导致 400/500）。
- [src/gpu/run.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/run.ts)
  - `LlamaRequest` 与 `transcribeArguments()` 按 `protocol` 分支生成 `llama-mtmd-cli` 参数（Cohere 模式适配 `v1.2.0` 音频转写参数与语言参数）。
- [src/gpu/provider.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/provider.ts)
  - `gpuProviderInfo()` 使用 `spec.languages` 而非写死 `['auto', 'zh', 'en']`。
  - `GpuProvider.run()` 将 `spec.protocol` 与 `input.language` 透传给 `LlamaServer` 和 `transcribeWithLlama()`；仅在 `spec.supportsHotwords` 为真时传入热词。
  - `GpuProvider.execute()` 继续统一执行 `checkTranscript()` 与 `trimShortTrailingMarks()`。
- [src/gpu/files.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/gpu/files.ts)
  - 复用现有双文件解析逻辑（`gpuLocalRoot` → `<dataRoot>/gpu/<spec.id>` → 从 `assets.json` 下载分片并解压 `.tar.zst`），无需破坏现有目录布局。

### 4.3 共享引擎目录与资产清单
- [src/engine/catalog.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/src/engine/catalog.ts)
  - `gpuDescriptors()` 读取 `spec.languages`；确认 `resolveVisibleProviders()` 与 `resolveBackendProvider()` 自动将 4 个 Cohere Provider 暴露给 DSH 插件与三端 IME（无需改动 IME 原生壳层，因 IME 动态读取引擎目录）。
- [runtime/assets.json](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/runtime/assets.json)
  - 新增 `llama.cpp-1.2.0.zip`（`"release": "cohere-v1"`）及 4 个 Cohere 模型压缩包记录（含 `"release": "cohere-v1"`、整包及各 `parts` 的 `sha256` 和 `bytes`）。
  - 注意：`llama.cpp-1.1.0.zip` 可视兼容测试需要决定移除或替换为 `1.2.0`，按项目升级清单同步更新测试断言。

### 4.4 文档与第三方声明
- [README.md](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/README.md)：在 Provider 表中补充 4 个 Cohere Transcribe 2.0 GPU Provider（含精度、显存要求、14 语言支持、是否支持热词说明）。
- [THIRD_PARTY_NOTICES.md](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/THIRD_PARTY_NOTICES.md)：补充 Cohere Transcribe 2.0（Apache-2.0）与 `llama.cpp v1.2.0` 的版本与许可声明。

---

## 5. 测试与验收计划

### 5.1 自动化测试更新与新增
1. [tests/assets.spec.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/tests/assets.spec.ts)
   - 更新 `llama.cpp-1.1.0.zip` 断言为 `llama.cpp-1.2.0.zip`（`release === 'cohere-v1'`）。
   - 校验 4 个 Cohere 压缩包条目格式、分片大小不超过 2 GiB、`parts` 字节总和等于整包 `bytes`、`assetUrl()` 正确拼出 `cohere-v1` URL。
2. [tests/gpu.spec.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/tests/gpu.spec.ts)
   - 更新 6 处硬编码的 `1.1.0` 字面量（`adoptSource`、`runtimePaths`、`discardOtherVersions` 等）。
   - 更新 `GPU_MODELS` 列表/排序/显存筛选与 `integerDotProduct` 能力门控测试，覆盖新增的 4 个 Cohere Provider。
   - 新增假二进制（fake `llama-server` / `llama-mtmd-cli`）测试用例，覆盖：
     - `openai-transcription` 协议下的 `/v1/audio/transcriptions` multipart 请求与 JSON 响应解析；
     - `auto` / `zh` / `en` 等语言参数透传；
     - `ping()` 走 `/health` 不误发 `/completion`；
     - `prepare` / `cancel` / 超时 / `unload` / VRAM 账本释放 / `checkTranscript()` 异常拦截。
3. [tests/engine.spec.ts](file:///home/yanhongbin/dsh-plugin/dsh-speech-multi/tests/engine.spec.ts)（如有 catalog/visibility 断言）
   - 确认 4 个 Cohere Provider 在共享引擎与 IME 目录中按显存正确可见，且不影响 IME 默认选择最小 CPU Provider（`multi-xasr`）的规则。

### 5.2 实机编译与端到端验收
1. **引擎编译验证**：在本机 Linux x86_64 编译 `llama.cpp v1.2.0`（产出 `llama-server` 与 `llama-mtmd-cli`）。
2. **Cohere Transcribe 2.0 实机转写**：使用现有中文录音样本，逐一验证 4 个精度（或至少 BF16/F16、Q8_0、Q6_K、Q4_K_M）的：
   - 实际显存占用（回填 `requiredBytes` / `expectedMemoryBytes`）；
   - 转写文本质量与推理耗时；
   - 中文 / 英文 / `auto` 语言检测表现；
   - 与 Qwen3-ASR 之间的模型切换（旧常驻 server 正确卸载、VRAM 账本归零、无残留进程）。
3. **Qwen3-ASR 回归验证**：使用升级后的 `llama.cpp v1.2.0` 回归验证至少一个现有 Qwen3-ASR Provider（含热词偏置），确保无回退。
4. **全量工程门禁**：
   ```bash
   pnpm typecheck && pnpm build && pnpm build:ime && pnpm test
   ```
   全部通过后，交付本地待上传的 `cohere-v1` 文件目录与最终变更汇总。

---

## 6. 风险与待确认项

| 风险 / 待确认项 | 说明与应对方案 |
| :--- | :--- |
| **模型来源与转换** | 桌面现有 4 个单文件 GGUF 不可用于 `llama.cpp v1.2.0`。执行阶段优先检查 Hugging Face 上 `ggml-org/cohere-transcribe-2.0-GGUF` 是否已提供齐备的 4 档 `model + mmproj`；若缺少某个精度（如 `Q6_K`），则用 `llama.cpp v1.2.0` 的 `llama-quantize` 基于 BF16/F16 权重本地量化补齐。 |
| **长录音切片上限** | Cohere Transcribe 2.0 单个音频窗口上限为 35 s（桌面 GGUF 元数据显示 `max_clip_s = 35`、`overlap_chunk_s = 5`）。需在阶段 1 实测 `llama-server` 的 `/v1/audio/transcriptions` 是否自动内部切片处理超过 35 s 的录音（如 212 s 样本）；若 `llama.cpp v1.2.0` 不自动切片，则需在 `GpuProvider` 侧复用现有 VAD/切片模块做分段转写并拼接。 |
| **`llama.cpp v1.2.0` 跨平台编译差异** | 升级版本后，Linux 可在本机实测编译；Windows（HIP/CUDA/Vulkan）与 macOS（Metal）的 CMake 选项兼容性需核对 `llama.cpp v1.2.0` release notes 与 CMakeLists 变更，确保无废弃参数。 |
| **Release 上传时序** | 本地开发与测试可先通过 `gpuLocalRoot` 离线验证，但完整下载链路的线上验证需在你创建并上传 `cohere-v1` Release 后进行。 |

---

## 7. T03 实机基准实测结果（2026-12-25）

### 7.1 测试环境与方法

- 机器 / GPU：AMD Radeon RX 7900 XTX（25.75 GB VRAM，card1），ROCm/HIP；`llama.cpp-1.2.0` 本机 HIP 构建（`gfx1100;gfx1036`），`llama-server` / `llama-mtmd-cli` 位于 `<dataRoot>/gpu/build-1.2.0-hip/bin/`。
- 样本：中文 13.052 s（CrispASR `paraformer_zh.wav`）、英文 11 s（`jfk.wav`）、长录音 212.48 s（`rec-2026-11-27T03-46-14.wav`）。
- 测量方式：在隔离临时 dataRoot 中符号链接真实已预置权重与编译产物，通过真实 `GpuProvider` 转写；每 20 ms 采样 `/sys/class/drm/card1/device/mem_info_vram_used` 得到进程加载/推理峰值，再减去启动前基线；稳态值同时以 `rocm-smi --showpids` 单进程 VRAM 交叉核对。CPU 侧取 `/proc/<pid>/status` 的 `VmRSS`。
- 说明：Linux HIP 默认将 `mmproj` 音频塔也 offload 到 GPU，因此实测 `requiredBytes` 包含音频塔；`expectedMemoryBytes` 为 GPU 峰值 + 服务进程 CPU RSS，均按 10 MB 向上取整。

### 7.2 三精度 Cohere Transcribe 2.0 实测数据

| Provider ID | 精度 | 模型 + mmproj 磁盘（精确字节） | 回填 `recommendedDiskBytes` | GPU 峰值 VRAM（sysfs / rocm-smi） | 回填 `requiredBytes` | 服务 VmRSS | GPU + CPU（回填 `expectedMemoryBytes`） | 13 s 中文推理耗时（首次 / 热态） | 212 s 长录音耗时 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `multi-gpu-cohere2-bf16` | BF16 | 302,485,856 + 3,954,474,240 = 4,256,960,096 B | 4.26 GB | 5,396,770,816 B / 5,396,254,720 B | 5.40 GB | 850,063,360 B | 6.26 GB | 1.177 s / 0.144 s | 2.474 s |
| `multi-gpu-cohere2-q8` | Q8_0 | 160,930,880 + 2,105,130,240 = 2,266,061,120 B | 2.27 GB | 3,353,038,848 B / 3,353,071,616 B | 3.36 GB | 790,794,240 B | 4.16 GB | 0.925 s / 0.147 s | 2.307 s |
| `multi-gpu-cohere2-q4` | Q4_K_M | 94,624,832 + 2,105,130,240 = 2,199,755,072 B | 2.20 GB | 3,331,678,208 B / 3,331,706,880 B | 3.34 GB | 798,388,224 B | 4.14 GB | 0.866 s / 0.129 s | 2.261 s |

- 中文（`language=zh`）三精度输出一致：`正是因为存在绝对正义所以我们接受现实的相对正义但是不要因为现实的相对正义我们就认为这个世界没有正义因为如果当你认为这个世界没有正义`（65 字符）；自动检测三精度均正确识别为中文，Q8/Q4 与 zh 输出一致，BF16 一次自动检测将“现实”识别为“现世”（近音差异）。
- 英文自动检测（`jfk.wav`）：最终复跑三精度均输出 `And so, my fellow Americans, ask not what your country can do for you, ask what you can do for your country.`（前一次运行 Q8 曾以句号断句，标点有轻微波动）。
- 长录音：切片前直连 `POST /v1/audio/transcriptions` 返回 400：`this encoder-decoder model takes a single media chunk, the audio may be too long`；T03 在 `src/gpu/provider.ts` 为 `openai-transcription` 协议按 ≤30 s 分段（能量 VAD + 静音点切分，`planBlocks`/`quietestCut`）并逐段转写拼接后，212.48 s 样本三精度全部成功，输出 851–865 字符（存在少量同音/近音识别误差）。

### 7.3 Qwen3-ASR 回归与切换释放

- 使用同一 `llama.cpp-1.2.0` 运行时回归 `multi-gpu-qwen3-1.7b-q8`：带热词 `["Kubernetes","Cohere Transcribe","DeepSeek Harness"]` 转写 13.052 s 中文（1.104 s，70 字符）与 212.48 s 长录音（1.090 s，166 字符，本机既有输出长度）均成功。
- Cohere Q8 → Qwen3 切换：旧 Cohere server 正常退出，`servers.json` 去除了 Cohere 记录，`vram-ledger.json` 释放 Cohere 预留并写入 Qwen3 预留；Qwen3 dispose 后进程退出、server/VRAM 账本清零，未遗留本任务后台 `llama-server`。
- T03 全量门禁与文档记录以 `delivery_report.md` 与 `verify_docs_and_gate.mjs` 为准。
