# dsh-speech-multi

Local speech-to-text providers for DSH, plus a system-level voice input method that shares the same
engine and models. Audio never leaves the machine, and a model is downloaded only when you prepare
that model.

One decoder runs on the CPU through sherpa-onnx. Seven more run on the GPU through a locally built
llama.cpp 1.2.0 — four Qwen3-ASR models and three Cohere Transcribe 2.0 precisions — and those
appear only on a machine that has a discrete graphics card. Two MiMo providers
run through CrispASR's resident GPU server; when no runtime is supplied, the plugin builds the
pinned CrispASR source on the machine during preparation. Fun-ASR and the CrispASR-backed X-ASR
providers are kept in the source tree but are hidden from registration.

The plugin is now a thin DeepSeek Harness client. Each provider runs in its own on-demand backend
process, addressed by (dataRoot, providerId); the plugin and the system IME connect to that same
backend instead of starting their own inference. One machine-level configuration file,
`<dataRoot>/config.json`, is written by the plugin and read by the engine and the IME. See
[Shared engine and system IME](#shared-engine-and-system-ime).

## Models

Each model is its own provider, so an unused model is never downloaded. A provider's backend owns
its preparation state and idle reclaimer, and both the plugin and the IME see the same state.

### On the CPU

| Provider id | Model |
|---|---|
| `multi-xasr` | X-ASR zh-en, with its own punctuation |

The Fun-ASR provider (`multi-funasr`) is kept in the source tree but hidden from registration.

### On the GPU

| Provider id | Model | Precision | GPU memory (required / expected) |
|---|---|---|---|
| `multi-gpu-qwen3-1.7b-bf16` | Qwen3-ASR 1.7B | BF16 | 4.63 GB / 5.20 GB |
| `multi-gpu-qwen3-1.7b-q8` | Qwen3-ASR 1.7B | Q8_0 | 3.12 GB / 3.50 GB |
| `multi-gpu-qwen3-06b-bf16` | Qwen3-ASR 0.6B | BF16 | 2.53 GB / 2.85 GB |
| `multi-gpu-qwen3-06b-q8` | Qwen3-ASR 0.6B | Q8_0 | 2.01 GB / 2.20 GB |
| `multi-gpu-cohere2-bf16` | Cohere Transcribe 2.0 | BF16 | 5.40 GB / 6.26 GB |
| `multi-gpu-cohere2-q8` | Cohere Transcribe 2.0 | Q8_0 | 3.36 GB / 4.16 GB |
| `multi-gpu-cohere2-q4` | Cohere Transcribe 2.0 | Q4_K_M | 3.34 GB / 4.14 GB |

All seven providers are served by the pinned **llama.cpp 1.2.0** runtime. The three Cohere
Transcribe 2.0 providers use its OpenAI-compatible `/v1/audio/transcriptions` endpoint, support 14
languages plus automatic detection (`auto`, `ar`, `de`, `el`, `en`, `es`, `fr`, `it`,
`ja`, `ko`, `nl`, `pl`, `pt`, `vi`, `zh`), and do not accept the system-prompt hotword list.
Recordings longer than 30 s are split at quiet points into ≤30 s windows before decoding and the
transcripts are joined. Their installed disk footprints are 4.26 GB (BF16), 2.27 GB (Q8_0) and
2.20 GB (Q4_K_M); Q4_K_M reuses the Q8_0 audio tower.

On an Intel Mac the Metal driver reclaims an idle model after a few seconds, so the next recording
pays about a second to put the weights back. There the plugin sends the resident server a one-token
request every `keepAliveSeconds` (three by default) to keep it busy. It never refreshes the idle
countdown, skips while a transcription is in progress, and stops after two failures — so an unused
model is still released on schedule.

Both archives are unpacked in-process — the model archives as `tar.zst` and the runtime source as
`zip` — so installing needs no `unzip` or `tar` on the machine, which is what Windows lacks.

A finished runtime is accepted by its format rather than its size: llama.cpp's Windows launcher is a
few kilobytes because the engine lives in a DLL beside it, and a size floor rejected a build that ran
perfectly well. Each platform checks the image it actually produces — a portable executable, ELF, or
Mach-O — so a truncated file is still refused.

A build's executables are looked for in every layout the generator may have chosen: beside `bin`,
inside a `Release` subdirectory, or under `Release/bin`. The first layout that exists is remembered,
because which one it is depends on the generator rather than on the operating system.

GPU tools are found by asking the environment first — `HIP_PATH`, `ROCM_PATH`, `CUDA_PATH`,
`CUDA_HOME`, `VULKAN_SDK` — then the search path every shell shares, then a short table of
conventional install locations. A fixed path is the last resort on purpose: distributions move
things, vendor tarballs unpack wherever the user chose, and Windows installs ROCm side by side per
version rather than in one place.

On Android the GPU is only reachable through the Android loader and, in practice, only through
OpenCL: the Vulkan backend returns correct text for BF16 alone on Adreno, while OpenCL handles every
precision the models ship in. The plugin therefore cross-compiles llama.cpp with a bionic toolchain
whose output names `/system/bin/linker64`, builds the OpenCL backend and leaves Vulkan out, and
places the two library links a finished runtime cannot find for itself. The build resolves its
platform from the host rather than from `process.platform`, which inside the guest reports linux;
taking the platform instead is what compiles a bionic target with the guest's own gcc. A runtime supplied through
`gpuRuntimeDir`, or the `DSH_GPU_RUNTIME` variable the App sets, is the fallback when that build
cannot be had.

Two consequences follow that do not exist elsewhere. A binary from the guest's own compiler binds the
guest's loader and can never open the driver, so a build is only accepted when its ELF interpreter is
the Android linker — the file format alone cannot tell the two apart. And the GPU cannot be named
until the runtime exists, because only the runtime can enumerate it, so on such a host every model is
registered up front and the device is resolved during preparation.

None of that applies elsewhere: other hosts keep building their own runtime, prefer a supplied one
over it, and pass a library path with one entry in it.

The built product is searched before any supplied runtime, and it carries copies of the three
libraries the toolchain provides, so it stands alone once built. A supplied runtime and a local build
share sonames; searching the supplied one first loads an old implementation against a new ggml, which
answers correctly and then aborts on exit.

The Adreno driver also faults while loading the audio tower onto the device, so on that host the
resident server is told to keep the tower on the processor. The option is part of the same tuning the
platform profile supplies, and the other profiles supply nothing, so their command lines are
unchanged.

Where there is no discrete card the integrated one is used instead: a phone has nothing else, and
refusing it would leave the plugin without a GPU. `gpuDeviceClass` overrides that — `discrete`
refuses the integrated part, `integrated` chooses it on purpose.

On Windows the backend is HIP or CUDA, and the built runtime carries the `.exe` suffix. The build
imports the MSVC environment first, then picks a generator that implements CMake's HIP language —
Ninja, else NMake, else a readable error before the build rather than after it — and names the
compiler: hipcc for a HIP build, because llama.cpp compiles those sources as ordinary C++ and MSVC
cannot parse the HIP headers; cl otherwise, so a ROCm install's own clang does not win by being
earlier on the path. A pip-installed ROCm is found through its virtual environment, which is not on
the path unless activated. A build directory
configured with a different generator is discarded, because CMake refuses to reuse it and the user
would otherwise have to find and delete it by hand. A HIP build names its GPU
architectures explicitly, because compiling for every card in the toolkit costs minutes per build.

On macOS the backend is Metal, which ships with the system. An Intel Mac offers only its discrete
card, since the integrated part is excluded like everywhere else; an Apple Silicon Mac has one GPU
whose memory is system memory and is treated the same way.

The largest card decides what is offered, at ninety percent of its nominal memory: a tenth is left
for what the driver keeps regardless. It is an estimate, not a measurement, and it is generous on
purpose — a card that drives no display has almost all of its memory free. Which model to run is
the user's decision, and a card that cannot hold one says so when the model is loaded.

The GPU providers are offered by what the card can hold, and the choice between them is yours:
every combination that fits is listed rather than auto-selected. Integrated graphics are never
used, even when their shared memory would appear large enough.

The llama.cpp runtime is compiled on the machine during preparation, from the source pinned beside the
models. That takes a while once; afterwards every transcription runs against the local build.

GPU residency is per provider. A client (the plugin or the IME) selecting a provider holds it; a
switch releases the old hold first, unloads the old provider when nobody holds it any more, and
then asks the engine to pre-check the new provider against the live reservations in
`gpu/vram-ledger.json`. Multiple GPU providers may stay resident when the card can hold them. A
failed pre-check keeps the new selection but marks it unavailable with the holder/needed/available
details; switching again clears that state and re-runs the whole sequence. The plugin's existing
DSH selection lock and settings page semantics are unchanged.

Every live model records its measured footprint in the shared ledger; entries from dead processes
are ignored and pruned. A process the plugin or IME started is written to `gpu/servers.json`, and
a backend starting for one provider stops only that provider's leftover runtime after checking its
command line. A busy provider is never stopped underneath a transcription.

### MiMo through CrispASR

| Provider id | Model | Precision |
|---|---|---|
| `multi-mimo-q8` | MiMo-V2.5-ASR | Q8_0 |
| `multi-mimo-q6` | MiMo-V2.5-ASR | Q6_K |

MiMo does not go through llama.cpp. The plugin uses a CrispASR 0.8.60 executable in server mode and
keeps the model resident after the first transcription. If `mimoBinary` is configured, that
executable is used as-is. Otherwise the first preparation downloads the pinned CrispASR source and
its pinned submodules from the `mimo-v1` release, builds the CLI with this machine's HIP, CUDA or
Vulkan toolchain, and installs the finished runtime under `<dataRoot>/crisp/`. The same preparation
downloads the variant's model archive when its two GGUF files are absent. It follows the same rules
as the GPU providers: residency is per provider, a switch releases the old hold and unloads the old
server only when no client still holds it or is using it, and `idleTimeoutMs` unloads an unused
server. Closing the plugin releases only the plugin's hold; a backend the IME still holds stays up.
Each provider expects its main GGUF and the matching audio-tokenizer GGUF; the pairs are
`mimo-asr-q8_0.gguf` with `mimo-tokenizer-q8_0.gguf`, and `mimo-asr-q6_k.gguf` with
`mimo-tokenizer-q6_k.gguf`.

Each request uses CrispASR's 30-second slices with zero overlap. MiMo returns no token timestamps,
so the generic 3-second overlap-save deduplication cannot remove the text it repeats at each seam;
zero overlap avoids those duplicates. A single unchunked pass is not a substitute: on a two-minute
recording it either stops early or starts repeating.

The model archives and the pinned source zips are published in the `mimo-v1` GitHub release and
listed with their SHA-256 digests in `runtime/assets.json`. A configured `mimoLocalRoot` still
wins when its files are present; otherwise preparation downloads the variant's archive into that
directory (default `<dataRoot>/mimo/`), verifies its parts, and extracts its two GGUF files. A
configured `mimoBinary` is used as-is. The source build accepts HIP, CUDA and Vulkan; other
backends need a supplied `mimoBinary`. Providers are offered when the GPU/VRAM gate passes and,
without an explicit binary, the detected backend can compile CrispASR from source; missing model
files then show as unprepared until preparation downloads them.

The providers use the same memory gate as the Qwen GPU models. A variant is hidden when the detected
GPU cannot hold it: the conservative requirements are about 9.7 GB for Q8_0 and 7.7 GB for Q6_K,
derived from the measured GPU weights (7494 MiB and 5786 MiB), the 608 MiB KV cache and runtime
buffer headroom on the RX 7900 XTX. A machine with no usable GPU sees no MiMo providers, and a
configured `mimoBinary` only chooses the runtime; it does not bypass this hardware gate.
`gpuVramOverrideBytes` can override the detected figure for testing. `hotwordsEnabled` and the
hotword list do not apply to MiMo: the model has no native hotword interface. Use a GPU-enabled
build for GPU inference; a supplied CPU build runs the same resident server on the processor when
the memory gate passes.

The source build uses the machine's toolchain: HIP with ROCm (and hipBLAS/rocBLAS) on AMD, CUDA on
NVIDIA, or Vulkan with `glslc`; it needs CMake and a C++ compiler as well. Optional Opus, AMR and
C2PA features are disabled. The first compile takes a few minutes; the runtime is replaced only after
a successful build. Source archives and their SHA-256 digests are pinned in `runtime/assets.json`,
are fetched from the `mimo-v1` release, and are cached under `<dataRoot>/.cache`. Linux and
Windows HIP are the exercised source-build platforms; CUDA and Vulkan use the same flow but were
not exercised here. On Windows HIP, hipcc strips the quotes from string-valued `-D` definitions
and links with `-nostdlib`; the native engine re-escapes those definitions in the generated build
command, and appends clang's compiler-rt builtins archive to the C++ standard libraries so the host
code's `__builtin_cpu_supports` can resolve `__cpu_model`. Other platforms and backends keep the
plain compiler command line. Android and macOS are out of scope for this provider.

### Hidden X-ASR CrispASR providers

These three providers are implemented but not registered (hidden) in this build.

| Provider id | Device | Precision | File |
|---|---|---|---|
| `multi-xasr-q8-cpu` | CPU | Q8_0 | `x-asr-zh-en-q8_0.gguf` |
| `multi-xasr-q8-gpu` | GPU | Q8_0 | `x-asr-zh-en-q8_0.gguf` |
| `multi-xasr-f16-gpu` | GPU | F16 | `x-asr-zh-en-f16.gguf` |

These providers reuse the shared CrispASR runtime (`mimoBinary`, or
`<dataRoot>/crisp/crispasr(.exe)` by default) and keep the model resident. The CPU variant starts
CrispASR with `--no-gpu`; the GPU variants only appear when a usable GPU is detected and the
device has room for them. Model files live under `<dataRoot>/xasr/`. Acquiring these GGUF files
and the CrispASR runtime is the shared
CrispASR environment preparation, so a provider whose files are absent stays unprepared.
X-ASR runs with CrispASR's greedy decoder and ignores the hotword list.

## Build and install from source

This package is not published to npm, and the repository does not commit build artifacts
(`lib/` and `bin/` are ignored). Download the source and build/package it yourself. Installing
requires Node 22 or newer for the DSH host, pnpm 10, and a Rust toolchain.

```bash
git clone https://github.com/744855705/dsh-speech-multi.git
cd dsh-speech-multi
pnpm install
pnpm typecheck
pnpm build
```

`pnpm build` writes the compiled TypeScript bridge to `lib/`. The speech engine is a native
Rust binary and must be staged into `bin/<platform>-<arch>/dsh-speech-engine`, together
with the matching `sherpa-onnx` / `onnxruntime` shared libraries, before the plugin can load.
The plugin never downloads its main engine at runtime.

On Linux x64/arm64, `scripts/stage-plugin-binaries.mjs` builds the engine with `cargo-zigbuild`
(glibc <= 2.31) and stages it. It needs `zig` and `cargo-zigbuild`
(`python3 -m pip install --user --break-system-packages cargo-zigbuild` or
`cargo install --locked cargo-zigbuild`). For `linux-x64` it also needs the two shared libraries
from `sherpa-onnx-linux-x64@1.13.8`:

```bash
npm pack sherpa-onnx-linux-x64@1.13.8 --pack-destination /tmp
mkdir -p /tmp/sherpa && tar -xzf /tmp/sherpa-onnx-linux-x64-1.13.8.tgz -C /tmp/sherpa
node scripts/stage-plugin-binaries.mjs --targets linux-x64 --lib-dir /tmp/sherpa/package
# ARM64 has no extra shared libraries to stage:
node scripts/stage-plugin-binaries.mjs --targets linux-arm64
```

For Windows and macOS, follow the `Stage plugin binaries` steps in
`.github/workflows/build-rust-release.yml`: build `dsh-speech-engine` for the host target and
copy it with the platform `sherpa-onnx` / `onnxruntime` libraries into `bin/win32-x64/` or
`bin/darwin-{x64,arm64}/`. The native input-method payloads are built with
`node ime/build-windows-package.mjs --lib-dir <dir>` and `node ime/build-macos-package.mjs` (see
`ime/windows/README.md` and `ime/macos/README.md`).

With `lib/` and `bin/` present, pack the plugin or point DSH at the built checkout:

```bash
pnpm pack
```

Then point DSH at the built checkout in **Settings → Plugins → Add plugin**, or install the
tarball produced by `pnpm pack` with your usual local plugin packaging flow. Do not use a
`github:` install: a fresh checkout has no `lib/` or `bin/` until it is built.

The manifest declares `engines.dsh: >=0.2.2-rc.1 <=0.5.0`, the same floor the previous FireRed
plugin used. This plugin calls a subset of that plugin's DSH surface — it registers providers and
drives `subprocess`, but no longer observes the speech catalog — so it does not need a newer
release. Outside the range, installation is refused with a readable reason instead of failing at
runtime.

### After installing

1. Restart DSH so the providers are registered.
2. Pick a recognizer in **Settings → Voice**, for example `multi-xasr`.
3. Press **Prepare** for that model. It downloads from the release pinned in
   `runtime/assets.json` and verifies every archive against its SHA-256 before using it.

Nothing is downloaded at runtime until you prepare a model, so the installed plugin costs no
disk or bandwidth by itself. Preparing a GPU model additionally compiles the runtime once.

### Removing the plugin

Disable or remove the bundle, then delete the model cache if you no longer need it:

```bash
rm -rf "${DSH_HOME:-$HOME/.dsh}/speech-to-text/multi"
```

The plugin never writes the profile's `cordis.patch.yml`. Its selection lock intercepts reads
only — it reports the locked provider from `snapshot()` and routes `resolve()` to it — because
persisting a selection through `configure()` outlives an uninstall and leaves the profile
pointing at a provider that no longer exists. If you hand-write a `defaultProvider` for this
plugin in your own profile patch, remember to remove that line when you uninstall it.

## Configuration

| Key | Default | Purpose |
|---|---|---|
| `enabledModels` | all four | Models to register, in registration order |
| `dataRoot` | `~/.dsh/speech-to-text/multi` | Verified models and the archive cache |
| `releaseBaseUrl` | placeholder | Release serving the archives listed in `runtime/assets.json` |
| `lockFile` | `~/.dsh/speech-multi-lock.json` | Selection lock, read-only for the plugin |
| `deviceTier` | `auto` | `light` / `standard` / `large`, or derived from total memory |
| `threads` | `8` | CPU threads per worker |
| `maxRecordingSeconds` | tier default | Overrides the tier ceiling |
| `idleTimeoutMs` | `7200000` | Two hours before an idle model releases its memory |
| `gpuEnabled` | `true` | Register the GPU providers when a discrete card is found |
| `gpuLocalRoot` | — | Directory that already holds the GGUF files; checked before any download |
| `gpuBinary` | — | An already-built `llama-mtmd-cli`; skips compiling the runtime |
| `gpuBackend` | — | Preferred `metal`, `hip`, `cuda` or `vulkan`; ignored when this machine cannot build it |
| `gpuVramOverrideBytes` | — | Device memory to assume instead of the detected figure; also applies to the MiMo memory gate |
| `gpuDeviceClass` | `auto` | `auto` prefers a discrete GPU and falls back to the integrated one; `discrete` or `integrated` restricts it |
| `downloadSegments` | `8` | Parallel range requests for a large archive |
| `buildJobs` | cores, capped by memory | Compiler processes for source builds, about one per two gigabytes |
| `keepAliveSeconds` | `0`, or `3` on an Intel Mac | Seconds between requests that keep a Metal model resident |
| `mimoEnabled` | `true` | Register runnable MiMo providers (subject to the GPU, memory and source-build gates) |
| `mimoBinary` | — | Absolute path to the `crispasr` executable; when omitted, the runtime is built from pinned source on first preparation; it does not bypass the memory gate |
| `mimoLocalRoot` | — | Directory for the four MiMo GGUF files; downloads and local files both use it; defaults to `<dataRoot>/mimo` |

The machine-level fields above (everything except the plugin-only `enabledModels`, `lockFile` and
hotword fields) are mirrored to `<dataRoot>/config.json` on activation. The plugin is its single
writer. The engine reads it directly; the IME reads it read-only and keeps its own settings in
`$XDG_CONFIG_HOME/dsh-speech-ime/config.json` (`%APPDATA%\dsh-speech-ime\config.json` on Windows).
The IME's settings cover provider, language, trigger key/mode, auto-commit vs preview, hotwords and
microphone. `ime-helper settings-web` opens the unified local Web settings center shared by the
three platforms: model preparation and preparation-lock management, the microphone picker, hotkey
recording, HUD/floating-mic appearance, position reset and a standalone permission/diagnostics
card, with the optional G9N9N remote as a collapsed card. It is opened from the fcitx5 addon
settings page, each native menu, or the installed desktop entry; see `ime/README.md`.

`releaseBaseUrl` points at the repository's own release; the shipped value is the project's
`models-v1` URL. Each asset record's `release` field selects another tag in the same repository
(`models-v2` for the Qwen3 GPU archives, `cohere-v1` for the Cohere Transcribe 2.0 models and the
llama.cpp 1.2.0 source, `mimo-v1` for the MiMo model and source archives).

### MiMo local files

The MiMo providers expect the four GGUF files under `dataRoot` unless `mimoLocalRoot` overrides
the directory. When a variant's pair is missing, preparation downloads and extracts its archive
there; files already present are not overwritten:

```text
~/.dsh/speech-to-text/multi/crisp/crispasr          # or crispasr.exe on Windows
~/.dsh/speech-to-text/multi/mimo/mimo-asr-q8_0.gguf
~/.dsh/speech-to-text/multi/mimo/mimo-tokenizer-q8_0.gguf
~/.dsh/speech-to-text/multi/mimo/mimo-asr-q6_k.gguf
~/.dsh/speech-to-text/multi/mimo/mimo-tokenizer-q6_k.gguf
```

Set `mimoBinary` or `mimoLocalRoot` when the files live elsewhere; both must be absolute paths.
When `mimoBinary` is omitted, preparation unpacks the pinned source into
`<dataRoot>/crisp-work/source-0.8.60` and builds in `<dataRoot>/crisp-work/build-0.8.60-<backend>`;
those directories are not needed once the runtime is installed. The runtime directory and the
`mimoBinary` directory are added to the loader path, so a supplied tarball's shared libraries must
sit next to its executable. A supplied `mimoBinary` must match this machine's GPU ABI; the source
build avoids that requirement by compiling against the local toolchain.

## Selection lock

`~/.dsh/speech-multi-lock.json`, read once at activation. A missing or malformed file leaves the
plugin unlocked rather than failing to start.

```json
{
  "schema": 2,
  "mode": "hard",
  "modelId": "multi-xasr",
  "allow": ["multi-xasr"]
}
```

- `soft` reports `modelId` from `snapshot()` and routes `resolve()` to it.
- `hard` also rejects selections outside `allow`.
- Omitting `allow` permits every model this plugin registers.

The lock never calls `configure()`. That matters: `configure()` persists the selection through
the settings service into the profile's `cordis.patch.yml`, so a lock that reasserted itself
that way would outlive its own uninstall and leave the profile pointing at a provider that no
longer exists — which disables speech input entirely. Intercepting reads only gives the same
behaviour with no disk write, so removing the plugin restores whatever was selected before.

## Shared engine and system IME

- **Providers and visibility**: `rust/crates/speech-engine/src/catalog.rs` is the single source for all providers.
  The visible set is `multi-xasr`, four Qwen3 GPU providers and two MiMo providers; `multi-funasr`
  and the three CrispASR X-ASR providers are hidden by the catalog's `hidden` flag and have no
  runtime switch. The plugin applies its own `enabledModels` filter on top; the IME does not inherit
  that plugin-only setting. The IME default is the visible CPU provider with the smallest advertised
  memory, currently `multi-xasr`.
- **Backends**: one process per `(dataRoot, providerId)`, started on demand by the first client and
  guarded by a single-instance lock and local socket (Unix socket on Linux and macOS, named pipe on Windows).
  There is no global daemon. Closing the plugin or the IME does not stop a backend another client
  still holds.
- **Three-platform visual contract**: `ime/shared/ui-spec.json` is the single source of truth
  shipped inside every installer payload: the 28%-corner rounded-square floating microphone in six
  states (`idle` `#1F6FEB`, `recording` `#CF222E`, `busy` `#6E7781`, `preview` `#1A7F37`, `error`
  `#D97706`, `disconnected` `#57606A`), the dark status HUD card (`#1C1C20` at 92%, 10 px radius,
  five states, 5 s error window) and the unified menu copy. macOS (AppKit/CoreGraphics), Linux
  (Qt6) and Windows (GDI+) render from that table, while the Rust IME helper embeds the JSON and
  the Web settings page at compile time.
- **Unified local Web settings center**: one loopback page (`ime/settings-web/`, opened with
  `dsh-speech-ime-helper settings-web`) serves all three platforms from the same native menus and
  desktop entries: model preparation and preparation-lock management, the microphone picker,
  hotkey recording with per-platform validation, auto-commit/preview and VAD options, HUD and
  floating-microphone appearance, position reset, and a standalone permission/diagnostics card;
  the optional G9N9N remote is a collapsed card on the same page. Saving applies immediately to a
  running helper.
- **Shared VRAM ledger**: GPU residency is per `(dataRoot, providerId)` and recorded in
  `<dataRoot>/gpu/vram-ledger.json`, including each live model's measured footprint; entries from
  dead processes are pruned, and the plugin and the IME pre-check against the same ledger, so one
  client cannot oversubscribe the card and a switch releases the old hold before the new one.
- **Preparation**: provider preparation still performs its own downloads and builds. Shared
  runtimes, model archives and VAD assets are guarded by files in `<dataRoot>/locks/`; a second
  preparer waits and is told that preparation is in progress. A lock whose owner process is gone is
  reported as stale but never cleared automatically. Only the IME exposes a clear action, with two
  confirmations (`ime-helper locks clear <name>` or the settings dialog); the DSH page is unchanged.
- **Linux IME**: `ime/linux/` is a C++/CMake fcitx5 addon providing a “语音输入” input source. It
  passes normal keys through, captures the trigger key (default hold `Ctrl+Alt+Space`, Esc cancels),
  shows state in preedit, and commits the helper's text. The addon also includes
  `dsh-speech-ime-overlay` (Qt6 Widgets/Network/DBus + LayerShellQt): a topmost no-activate floating
  microphone button shown by default at the lower-right of the work area, draggable, with the same
  left-click `toggle-dictation`/preview-confirm behavior, state colours, right-click menu, tray icon
  and `floatingMicSize` live sizing as Windows. It starts when the fcitx5 input method activates or
  from its desktop entry (no login autostart), stays running when switching input methods, and
  exits only from 退出; its watchdog restarts the native helper with 2/4/8/15 s backoff. The overlay
  needs `qt6-base` and `layer-shell-qt`. It draws the same dark status/preview/error HUD as the
  other platforms (`OverlayHudWindow`, `#1C1C20` at 92%): on Wayland it anchors above the floating
  button or bottom-centre, on X11 near the pointer/caret, while the fcitx5 preedit keeps the inline
  status and notifications stay a fallback.
  The native Rust helper (`dsh-speech-ime-helper`, built from `rust/crates/ime-helper`) owns the
  control socket, provider selection and recording through `pw-record`, `parecord` or `arecord`
  at 16 kHz mono PCM16, and launches the sibling `dsh-speech-engine`. The Web settings page is
  `dsh-speech-ime-helper settings-web`; build the payload with `node ime/build-linux-package.mjs`
  (it does not install anything). The builder compiles the Rust helper/engine, installs them with
  the `sherpa-onnx`/`onnxruntime` shared libraries under `/usr/lib/dsh-speech-ime` plus a
  `/usr/bin/dsh-speech-ime-helper` symlink, and embeds no Node runtime or `node_modules`.
  `ime/linux/PKGBUILD` packages that payload; `python` is only an optional IBus frontend dependency.
- **Windows IME**: `ime/windows/` contains the tray helper (single global hotkey source,
  microphone icon), a TSF text service that commits final transcripts, and a Web settings entry.
  Microphone capture uses the in-process native WASAPI implementation of
  `dsh-speech-ime-helper.exe` (no separate recorder executable). The tray's **设置...** menu opens
  the shared Web settings page via `dsh-speech-ime-helper.exe settings-web` (no PowerShell); the
  installer also adds a Start Menu shortcut **DSH 语音输入设置** to the same page. The tray reads
  the parsed hotkey from the native helper's `hello`/`settings` events so changes apply without a
  restart; when a
  TSF context owns the focus the helper marks text events for that socket only and the tray
  skips SendInput, otherwise the tray inserts with SendInput Unicode. In every input-method
  mode the tray shows one unified topmost click-through HUD below the text caret with
  `● 录音中…`, `… 识别中`, `… 准备中`, the optional `autoCommit=false` preview text plus
  Enter/Esc hints, and `输入到：<foreground window title>`. The TSF service no longer draws
  status or preview composition text at the caret; it keeps an invisible zero-length
  composition target only so the final transcript still commits through the same path (with
  an `ITfInsertAtSelection` fallback). The HUD's left edge aligns with the caret's left edge
  and its top edge sits on the line below the caret. Caret location uses the Win32 caret
  first and the UI Automation focused TextPattern selection rectangle for Chromium/Electron
  windows, falling back to the pointer only last; the HUD is clamped to the work area and
  refreshed every 300 ms. A helper disconnect hides the HUD. The installer
  no longer creates a login Startup shortcut (it removes a legacy one on upgrade and leaves the
  finish-page launch checkbox unchecked): the tray/helper starts only when the user launches it
  manually or switches to the DSH input method, whose TSF `Activate` starts the tray on demand;
  switching away keeps it running until **退出**. The global hotkey still works without
  switching input methods, leaving Microsoft Pinyin and other input methods unchanged. A small
  topmost, no-activate floating microphone button (30 px logical, system-DPI scaled, GDI+ 28%
  rounded square with the six-state palette from `ime/shared/ui-spec.json`) starts/stops local
  recording by left click (`toggle-dictation` server message; independent of the hold/toggle hotkey
  setting), confirms a preview on left click, and can be dragged or hidden from the tray menu. Its
  size is adjustable in the Web settings page's 语音输入设置 card (floatingMicSize, 20–64 px,
  default 30; stored in the IME config and applied live to the tray). Right click opens a popup menu
  (取消录音 while recording; 确认上屏/取消预览 while previewing; 打开设置…, 隐藏/显示麦克风悬浮窗,
  打开配置目录, 退出). The six-state colours show idle/recording/busy/preview/error/disconnected.
  The installer sets
  `CloseApplications=no`/`RestartApplications=no`, `SolidCompression=no`, stops only
  input-method-owned processes under `{app}` through
  `dsh-speech-ime-helper.exe stop-self --app-dir "{app}"` (skipped when the helper is not
  installed yet, and never extracted to `%TEMP%`), and registers a per-build content-hashed TSF
  DLL (`dsh-speech-ime-tsf-<hash>.dll`) that is never overwritten on upgrade
  (`onlyifdoesntexist`), so upgrading never asks to close DeepSeek Harness or unrelated apps.
  An optional Authenticode signing hook is available through `ISCC /DDSH_SIGN_TOOL_NAME=...`.
  `node ime/build-windows-package.mjs --lib-dir <dir>` builds the Rust helper/engine and the
  MSVC/CMake native targets and stages the payload together with the sherpa-onnx/ONNX Runtime
  DLLs; no Node runtime is bundled.
  `ime/windows/installer.iss` is compiled with Inno Setup into
  `ime/windows/dist/dsh-speech-ime-setup.exe`. The Windows host build and installer compile were
  run here; installing and live testing TSF composition/microphone/remote are left to the user.
  See `ime/windows/README.md`.
- **macOS IME (InputMethodKit)**: `ime/macos/` contains a Swift input method bundle whose server
  talks to the same native Rust IME helper over its control socket. The app process carries the IMK
  controller plus the macOS desktop surfaces: a global `CGEventTap` hotkey (with IMK fallback
  that releases on modifier polling or a second press and helper-side queued release),
  menu-bar and CoreGraphics 28%-rounded-square floating microphone controls, the unified dark
  caret-following HUD (`#1C1C20` card with async, timeout-bounded Accessibility lookups), CGEvent
  Unicode text fallback and a 1 s helper watchdog with 2/4/8/15 s backoff. The recorder supports
  `--list-devices`/`--device` with streaming WAV output. Committed text uses `insertText` while an
  IMK client is active and falls back to CGEvent injection otherwise. The helper's single
  instance is decided by the OS socket binding, not a file lock. The bundle executable also
  implements `--record` (AVAudioEngine → 16 kHz mono PCM16 WAV), `--inject-key`/`--inject-media`/
  `--inject-text` (CGEvent) and `--access` (Accessibility probe), and the Rust helper's macOS
  branches call those modes. Build a staged `.app` on macOS with
  `node ime/build-macos-package.mjs`; it defaults to the host architecture (Intel x86_64 on an
  Intel Mac) and supports `--universal`, which builds both Swift and Rust slices and merges them
  with `xcrun lipo -create`. The per-slice sherpa-onnx/ONNX Runtime dylibs are supplied through
  `--lib-dir-x64`/`--lib-dir-arm64` (or `DSH_SHERPA_LIB_DIR_X64`/`DSH_SHERPA_LIB_DIR_ARM64`);
  the bundle contains no Node runtime or `node_modules`. The macOS remote
  layer follows the latest address ↔ CoreBluetooth UUID identity binding and per-frame/report
  source filtering from the DSH remote plugin. The app and remote helper were compiled, signed
  and exercised locally on this Mac; installing the input source, TCC grants, real dictation and
  a physical remote remain manual. See `ime/macos/README.md` and `ime/README.md`.
- **Triggers and remote controls**: `rust/crates/ime-helper/src/triggers.rs` defines the trigger
  hub that emits press/release/cancel/confirm. The keyboard addon is the first source; the optional
  G9N9N remote adds its own capture path in `rust/crates/ime-remote/` (the Win32 and Darwin
  native helper sources remain under `ime/remote/host/platform/`) without changing the local
  recording path.
  The remote is off by default, must be bound to one explicitly selected remote, and never
  auto-selects or checks for another process using it. Its microphone key always uses the remote
  microphone; every other trigger (hotkey and mapped IME functions) uses the system default
  microphone. The remote's 14 HID keys default to not taken over and can be mapped to shortcuts,
  launching apps/URLs, IME actions, shell commands or media keys. Linux keyboard/media injection
  uses `/dev/uinput`; Windows uses the helper described in `ime/README.md`; macOS uses the
  InputMethodKit bundle's CGEvent bridge.
- **Enhancements**: VAD trailing-silence auto-stop (`vadAutoStop`), preview-confirm mode with a
  two-entry fcitx5 candidate list (“上屏” / “取消”), an IBus source skeleton (`ime/linux/ibus/`) and
  the settings dialogs are included. IBus was not run in this environment; streaming remains out of
  scope.

## Device tiers

The tier decides how long a recording may be. Both CPU decoders stay inside the lightest tier, so
they are offered everywhere.

| Tier | Memory | Recording ceiling |
|---|---|---|
| `light` | under 8 GiB | 60 s |
| `standard` | under 16 GiB | 120 s |
| `large` | 16 GiB and above | 300 s |

Recordings past the ceiling are rejected before decoding rather than exhausting memory. A GPU
provider is independent of this: it is offered when the card can hold the model, and it accepts
recordings up to the ceiling it was given.

## Transcript inspection

A decode that produces no text, a leaked control token (`<sil>`, `<unk>`, `language`), far fewer
characters than the recording warrants, or a repeated passage is rejected and reported instead of
returned. There is no automatic retry: a result that fails inspection is a recording to redo, not
a model to switch.

## Voice activity detection

Speech regions come from two neural detectors in a chain, both driven by the same Kaldi-style
80-bin log-mel frontend in `src/vad/`:

1. **FSMN-VAD** is tried first. It is a DFSMN over LFR-stacked frames and threads four recurrent
   caches through the utterance.
2. **FireRedVAD** is tried when the first model is missing or throws. It is stateless, so it needs
   only its own normalisation on top of the shared frontend.
3. **Energy detection** is the last resort, used when neither model is installed.

Both networks were trained on 16 kHz mono audio whose samples carry int16 scale rather than the
`[-1, 1]` range the WAV decoder returns; the frontend applies that scale, because without it the
models keep returning plausible-looking scores that mean nothing.

The two detectors disagree about what their score means, which is why each declares its own
polarity: FSMN reports a silence score, FireRedVAD a speech score.

## Hotwords

A built-in list of developer and AI vocabulary lives in `src/hotwords.ts`, opening with the
dictation commands (执行, 确认, 取消, 推送, 提交 …) because a misheard command runs the wrong
action, and closing with 热词, the name of the feature itself; `hotwords` in the
configuration appends your own terms and `hotwordsEnabled` switches the whole list off.

A configuration may hold up to **400** terms. The GPU providers receive all of them, measured
harmless up to six hundred real terms. The CPU prompt carries the first hundred terms instead, because
Fun-ASR-Nano is exported with a fixed 1024-token budget shared with the audio: a longer prompt makes
it truncate the audio away and return an empty transcript rather than an error.

What matters is relevance rather than count: a list of terms nobody says costs nothing, but a list
of meaningless strings rewrites the transcript.

The GPU providers receive the terms as a system message, the place the model was trained to read
them. Only the families that read the list as a prompt receive it, which is why `hotwordsModels`
defaults to `['funasr']`. X-ASR can only bias under `modified_beam_search`, and forcing that mode on
dictation measured worse than the greedy decoder it uses without the list, so it stays out by
default.

## Known gaps in this build

- The fcitx5 addon was compiled as a module and the helper socket protocol was exercised, but the
  addon was not installed into a live fcitx5 session or typed into real applications here.
- The Windows tray helper, in-process Rust WASAPI recording, TSF text service and remote helper were built on the
  Windows host and the Inno Setup package was produced, but the text service was not registered or
  installed in this task; live TSF composition, microphone capture and the physical remote paths
  remain the user's install test. The Windows 10 path for the 26.2 ETW key transport is unvalidated.
- The macOS InputMethodKit app, its native UI/hotkey tap/helper supervisor and the copied Swift
  remote helper compile and run on this Mac; the staged app was verified with workspace paths
  (menu-bar item, floating button, HUD, hotkey tap, preview keys, settings reload, helper
  restart and stale-socket recovery). Installing and selecting the input source in a real login
  session, TCC permission grants, live microphone dictation and a physical remote remain manual.
  The default Control+Option+Space chord is also a macOS symbolic shortcut (“Select the next
  source in the Input menu”); the app detects and warns about the conflict, and the system
  shortcut must be disabled in System Settings → Keyboard → Keyboard Shortcuts → Input Sources.
  Ad-hoc macOS builds pin their designated requirement to the bundle identifier so granted TCC
  permissions survive rebuilds; after replacing a pre-0.1.6 build, remove and re-add the old
  Accessibility entry once.
- The IBus engine was not run (IBus is absent in this environment). Remote-control trigger capture
  is intentionally left as an interface only.
- The plugin still registers all visible providers at activation; the engine backends start only
  when a client first asks for status/preparation/transcription.
- Both neural detectors are trained on 16 kHz mono audio. A recording at another rate falls back
  to the energy detector rather than being resampled.
- The VAD thresholds are fixed in configuration and are not tuned per microphone.
- On RADV/RDNA3 the Vulkan MiMo path needs FP16 compute disabled; the plugin sets
  `GGML_VK_DISABLE_F16=1` for the CrispASR server so it returns text instead of an empty transcript.
- The GPU runtime is built with Metal, HIP, CUDA or Vulkan depending on what the machine has.
  On Linux the HIP build of llama.cpp 1.2.0 has been exercised end to end on an AMD RX 7900 XTX
  for Qwen3-ASR and all three Cohere Transcribe 2.0 precisions (including 212 s recordings); Metal,
  CUDA and Windows builds have been verified against recorded tool output and unit tests, not on
  the machines themselves.
- The MiMo GGUF files are locally supplied; the plugin does not download them. Without
- MiMo model archives and CrispASR source zips are downloaded from the `mimo-v1` GitHub release on
  first preparation; local files and `mimoBinary` still take precedence. Without `mimoBinary`, the
  runtime is compiled from pinned CrispASR 0.8.60 source with the machine's detected HIP, CUDA or
  Vulkan toolchain. The Linux source build has been exercised end to end with ROCm 10.2 on an AMD
  RX 7900 XTX and 212-second recordings for Q8_0 and Q6_K. On Windows, the HIP source build has been
  exercised from a clean build directory: the CLI starts, reports version 0.8.60 and lists the CPU
  and HIP backends; a transcription with a MiMo model has not been run there. Windows CUDA and
  Vulkan have not been run; Android and macOS are not part of this provider. MiMo's VRAM
  thresholds are conservative estimates from one ROCm machine, so a different driver or GPU
  generation should be checked for false negatives. MiMo has no native hotword interface and
  ignores the hotword list.


## License

Apache-2.0. Redistributed model weights and their upstream licenses are listed in
`THIRD_PARTY_NOTICES.md`.
