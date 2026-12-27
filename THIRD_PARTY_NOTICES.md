# 第三方组件声明 / Third-Party Notices

`dsh-speech-multi` 插件代码以 **Apache-2.0** 发布，见根目录 `LICENSE`。插件下载的模型归档和推理框架源码归档来自多个上游，各自保留原有许可证，**并非全部适用 Apache-2.0**。`mimo-v1` release 的许可证文本、模型卡与说明汇总在 release 资产 `mimo-v1-licenses.zip` 中。

## Cohere Transcribe 2.0 models (`cohere-v1`)

| 归档 | 内容 | 上游 | 许可证 | 是否修改 |
|---|---|---|---|---|
| `cohere-transcribe-2-bf16.tar.zst` | Cohere Transcribe 2.0 BF16 主模型 + BF16 音频塔 | [CohereLabs/cohere-transcribe-2.0](https://huggingface.co/CohereLabs/cohere-transcribe-2.0) | Apache-2.0 | **已修改**：转换为 llama.cpp GGUF（`model + mmproj`）并打包 |
| `cohere-transcribe-2-q8_0.tar.zst` | Cohere Transcribe 2.0 Q8_0 主模型 + Q8_0 音频塔 | 同上 | Apache-2.0 | **已修改**：量化为 Q8_0 并打包为 llama.cpp 双文件 |
| `cohere-transcribe-2-q4_k_m.tar.zst` | Cohere Transcribe 2.0 Q4_K_M 主模型 + Q8_0 音频塔（复用） | 同上 | Apache-2.0 | **已修改**：量化为 Q4_K_M 并打包为 llama.cpp 双文件 |

Cohere Transcribe 2.0 模型权重采用 **Apache License 2.0**；上述 GGUF 归档及音频塔按 `llama.cpp` 的 `model + mmproj` 双文件格式分发。

## llama.cpp inference source (`cohere-v1`)

| 归档 | 组件 | 上游 | 许可证 | 是否修改 |
|---|---|---|---|---|
| `llama.cpp-1.2.0.zip` | llama.cpp **1.2.0** 推理框架源码（含 Cohere Transcribe 2.0 `mtmd` 支持） | [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp) | MIT | 未修改 |

`llama.cpp 1.2.0` 源码归档随 `cohere-v1` release 分发；插件在目标机器上按平台编译出 `llama-server` 与 `llama-mtmd-cli`。其许可证为 MIT（Copyright (c) 2023-2026 The ggml authors）。

## MiMo-V2.5-ASR models (`mimo-v1`)

| 归档 | 内容 | 上游 | 许可证（上游标注） | 是否修改 |
|---|---|---|---|---|
| `mimo-v2.5-asr-q8_0.tar.zst` | MiMo-V2.5-ASR Q8_0 主模型 + MiMo-Audio-Tokenizer Q8_0 | [XiaomiMiMo/MiMo-V2.5-ASR](https://huggingface.co/XiaomiMiMo/MiMo-V2.5-ASR)、[MiMo-Audio-Tokenizer](https://huggingface.co/XiaomiMiMo/MiMo-Audio-Tokenizer) | 模型卡 `license: mit`；官方代码仓库 LICENSE 为 Apache-2.0；tokenizer 为 MIT | **已修改**：转换为 GGUF 并量化为 Q8_0 |
| `mimo-v2.5-asr-q6_k.tar.zst` | MiMo-V2.5-ASR Q6_K 主模型 + MiMo-Audio-Tokenizer Q6_K | 同上 | 同上 | **已修改**：转换为 GGUF 并量化为 Q6_K |

MiMo-V2.5-ASR 的 Hugging Face 模型卡（下载日期 2026-12-16，文本见 `mimo-v1-licenses.zip` 内 `MODEL-CARD-MiMo-V2.5-ASR.md`）标注 `license: mit`；官方 GitHub 仓库的 `LICENSE` 为 Apache License 2.0。为覆盖两种上游口径，许可证包同时附带 MIT 与 Apache-2.0 文本；再分发前请以最新上游声明为准。

## CrispASR inference source (`mimo-v1`)

| 归档 | 组件 | 上游 | 许可证 | 是否修改 |
|---|---|---|---|---|
| `crispasr-v0.8.60.zip` | CrispASR 0.8.60 主源码 | [CrispStrobe/CrispASR](https://github.com/CrispStrobe/CrispASR) | MIT | 未修改 |
| `ggml-b2c04a7.zip` | ggml 子模块 commit `b2c04a757044b418009c9ec7b36485429f0b714e` | [CrispStrobe/ggml](https://github.com/CrispStrobe/ggml) | MIT | 未修改 |
| `c2pa-audio-e40329b.zip` | c2pa-audio 子模块 commit `e40329b83f16f67bb5ddc7bb13ae18de0a9376fc` | [CrispStrobe/c2pa-audio](https://github.com/CrispStrobe/c2pa-audio) | MIT | 未修改 |

三个源码 zip 解压后组合为 `crisp-work/source-0.8.60`；源码内部各第三方组件的声明见 `crispasr-v0.8.60.zip` 内的 `THIRD_PARTY_NOTICES.txt`。

## X-ASR GGUF models (CrispASR)

| 文件 | 内容 | 上游 | 许可证 | 是否修改 |
|---|---|---|---|---|
| `x-asr-zh-en-q8_0.gguf` | X-ASR zh-en Q8_0 | [GilgameshWind/X-ASR-zh-en](https://huggingface.co/GilgameshWind/X-ASR-zh-en)、[cstr/x-asr-zh-en-GGUF](https://huggingface.co/cstr/x-asr-zh-en-GGUF) | Apache-2.0 | **已修改**：转换为 GGUF 并量化为 Q8_0 |
| `x-asr-zh-en-f16.gguf` | X-ASR zh-en F16 | 同上 | Apache-2.0 | **已修改**：转换为 GGUF（F16） |

## CPU model archives (`models-v1`)

| 归档 | 组件 | 上游 | 采用的版本 / 导出版 | 许可证 | 是否修改 |
|---|---|---|---|---|---|
| `xasr-zh-en-punct-int8.tar.zst` | X-ASR zh-en (带标点) | [Gilgamesh-J/X-ASR](https://github.com/Gilgamesh-J/X-ASR) | sherpa-onnx 导出版 2026-06-03，int8 | Apache-2.0 | 未修改 |
| `funasr-nano-1024-int8.tar.zst` | Fun-ASR-Nano-2512 | [FunAudioLLM/Fun-ASR-Nano-2512](https://huggingface.co/FunAudioLLM/Fun-ASR-Nano-2512) | 原始权重；ONNX 导出取自 [zengshuishui/FunASR-nano-onnx](https://www.modelscope.cn/models/zengshuishui/FunASR-nano-onnx) 的 `llm_int8_max_token_1024` | Apache-2.0 | 未修改（仅选用上游 `max_total_len=1024` 的导出变体） |
| `qwen3-asr-0.6b-int8.tar.zst` | Qwen3-ASR 0.6B | [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) | sherpa-onnx 导出版 `2026-03-25`，int8 | Apache-2.0 | 未修改 |
| `firered-asr2-aed-int8.tar.zst` | FireRedASR2-AED | [FireRedTeam/FireRedASR2-AED](https://huggingface.co/FireRedTeam/FireRedASR2-AED) | sherpa-onnx 导出版，int8 | Apache-2.0 | 未修改 |
| `punctuation.tar.zst` | FireRedPunc | [FireRedTeam/FireRedASR2S](https://huggingface.co/FireRedTeam/FireRedASR2S) | 标点模型 | Apache-2.0 | **已修改**：权重由 fp32 转换为 fp16 |
| `punctuation.tar.zst` | CT-Transformer 标点 | FunASR 系列，经 sherpa-onnx 发布 | int8 | Apache-2.0 | 未修改 |

## 运行时与随包原生组件

插件与三端输入法的语音引擎已统一为 Rust 单一技术栈；Node 时代的
`sherpa-onnx-node` / `onnxruntime-node` / `@huggingface/tokenizers` 运行时依赖
已全部移除。当前分发与依赖如下：

| 组件 | 版本 | 许可证 | 分发方式 |
|---|---|---|---|
| sherpa-onnx C API（`libsherpa-onnx-c-api.so` / `.dylib` / `sherpa-onnx-c-api.dll`） | 1.13.8 | Apache-2.0 | 随三端 IME 与 DSH 插件二进制分发 |
| ONNX Runtime（`libonnxruntime.so` / `.dylib` / `onnxruntime.dll`） | sherpa-onnx 1.13.8 随附 | MIT | 随三端 IME 与 DSH 插件二进制分发 |
| Rust crates（`rust/Cargo.lock` 锁定） | 见 lockfile | 以各 crate 声明为准（以 MIT / Apache-2.0 为主，另有 BSD-3-Clause、ISC 等） | 静态编入 `dsh-speech-engine` / `dsh-speech-ime-helper` |
| `@deepseek-ai/schemastery` | ^3.19.0 | Apache-2.0 | 由插件 `package.json` 声明并从 npm 安装 |

三端 IME（Linux fcitx5 addon、Windows 托盘/TSF、macOS InputMethodKit app）不再内嵌
`node` / `node.exe` / `node_modules`，其运行时只有原生 Rust 二进制与上表动态库。

## 免责声明

这些模型与源码按 **"AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND** 提供，不附带任何明示或暗示的担保。使用前请自行评估其在你场景下的适用性与合规性。

## G9N9N remote controller host code

`rust/crates/ime-remote/` contains code adapted from
[`dsh-g9n9n-remote`](https://github.com/744855705/dsh-g9n9n-remote) version `0.3.0-rc.4.0.1` (commit `dbae54a`;
macOS remote identity/isolation changes synced from commit `4e41526`),
licensed under the Apache License, Version 2.0 (Copyright 2026 744855705). The adapted copy keeps
the device protocol, platform transports, voice/key sessions and settings-page geometry; the DSH
client routes, DOM key actions and official-speech transcriber are not included. The preserved
native remote helper sources live under `ime/remote/host/platform/{win32,darwin}/helper/` and
the macOS Bluetooth profile under `ime/remote/host/platform/darwin/profiles/`. It is packaged
with the system IME, not with the DSH speech plugin. The source note is repeated in
`ime/remote/NOTICE.md`.
