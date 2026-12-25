/**
 * Export cross-language golden fixtures from the baseline TypeScript implementation.
 *
 * Run from the repository root with: pnpm exec tsx rust/scripts/export-golden-fixtures.ts
 * Every value below is produced by calling the real baseline modules under src/ and ime/;
 * nothing is hand-written. Bytes are recorded as lowercase hex strings and numeric arrays
 * are rounded to nine decimal places so the JSON stays compact and deterministic.
 */
import { createHash } from "node:crypto"
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { cpus, tmpdir, totalmem } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

import { planBlocks, quietestCut, assertWithinHardCap, CUT_WINDOW_SAMPLES } from "../../src/chunking.ts"
import { checkTranscript, contentLength, PUNCTUATED_FROM_CHARS, sanitize, trimShortTrailingMarks } from "../../src/health.ts"
import { BUILTIN_HOTWORDS, HOTWORD_CONFIG_LIMIT, HOTWORD_CPU_PROMPT_TERMS, mergeHotwords, phrasesFor, promptFor } from "../../src/hotwords.ts"
import { detectSpeech, FRAME_SAMPLES } from "../../src/vad.ts"
import { applyMeanScale, applyShiftScale, FEATURE_DIM, FEATURE_SAMPLE_RATE, lfr, logMel } from "../../src/vad/fbank.ts"
import { decodeWave } from "../../src/runtime/wav.ts"
import { decodeMessages, encodeMessage, ENGINE_PROTOCOL_VERSION, engineEndpoint } from "../../src/engine/protocol.ts"
import { defaultSharedConfig, SHARED_CONFIG_VERSION, sharedConfigFromPlugin, sharedConfigPath, sharedToConfig } from "../../src/engine/shared-config.ts"
import { gpuStateDirectory, InsufficientVramError, precheckVram, readVramReservations, releaseVram, reserveVram, vramLedgerPath, vramReservationOf } from "../../src/engine/gpu-ledger.ts"
import { readSelections, releaseSelection, selectionFilePath, selectionHolders, switchSelection } from "../../src/engine/selection.ts"
import { writeJsonState } from "../../src/engine/state-file.ts"
import { Config as ConfigSchema } from "../../src/config.ts"
import { DEFAULT_MODEL_ID, MODELS, modelIds, modelsByPriority } from "../../src/catalog.ts"
import { COHERE_LANGUAGES, CONTEXT_LONG, CONTEXT_SHORT, GPU_MODELS, SHORT_RECORDING_SECONDS, contextFor, runnableGpuModels, supports, unsupportedReason } from "../../src/gpu/spec.ts"
import { MIMO_LANGUAGES, MIMO_MODELS, mimoLanguage, runnableMimoModels } from "../../src/mimo/spec.ts"
import { XASR_LANGUAGES, XASR_MODELS, runnableXasrGpuModels, xasrLanguage } from "../../src/xasr/spec.ts"
import { assetFor, loadManifest } from "../../src/runtime/assets.ts"
import { AdpcmDecoder, FrameAccumulator } from "../../ime/remote/host/devices/adpcm.ts"
import { ATVV, OP, REFERENCE_CONTROL_LAYOUT, getCapabilitiesFrame, microphoneCloseFrame, microphoneExtendFrame, microphoneOpenFrame, parseCapabilities, parseControl } from "../../ime/remote/host/devices/atvv.ts"
import { INDEXED_USAGE, KEYS, USAGE, edgesOf, keysOf } from "../../ime/remote/host/devices/g9n9n.ts"
import { MAX_CONTROL_BYTES, classifyFrame } from "../../ime/remote/host/devices/frame-classifier.ts"
import { frameBelongsTo } from "../../ime/remote/host/core/device-assignment.ts"
import { normalizeAddress } from "../../ime/remote/host/core/address.ts"
import { parseChord } from "../../ime/remote/actions/chord.ts"
import { darwinHotkeySpec, linuxHotkeySpec, platformHotkeySpec, windowsHotkeySpec, LINUX_X11_KEYSYMS } from "../../ime/helper/hotkey-spec.ts"
import { WINDOWS_VK_CODES, windowsVirtualKeyCodes } from "../../ime/remote/actions/win32.ts"
import { MACOS_KEY_CODES, macosKeyMapping } from "../../ime/remote/actions/darwin.ts"

const NL = String.fromCharCode(10)
const here = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(here, "..", "..")
const fixturesDir = join(repoRoot, "rust", "fixtures")
const BASE_COMMIT = "b56a1bc"

function round(value: number, digits = 9): number {
  if (!Number.isFinite(value)) return value
  const rounded = Number(value.toFixed(digits))
  return Object.is(rounded, -0) ? 0 : rounded
}

function roundAll(values: ArrayLike<number>, digits = 9): number[] {
  const out: number[] = []
  for (let index = 0; index < values.length; index += 1) out.push(round(values[index] ?? 0, digits))
  return out
}

function sha256Hex(data: string | Uint8Array): string {
  const hash = createHash("sha256")
  hash.update(typeof data === "string" ? Buffer.from(data, "utf8") : data)
  return hash.digest("hex")
}

function toHex(bytes: Uint8Array): string {
  let out = ""
  for (const byte of bytes) out += byte.toString(16).padStart(2, "0")
  return out
}

function toBase64(bytes: Uint8Array): string {
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64")
}

function hexBytes(text: string): number[] {
  const bytes: number[] = []
  for (let index = 0; index + 1 < text.length; index += 2) bytes.push(Number.parseInt(text.slice(index, index + 2), 16))
  return bytes
}

function encodeInt16Wav(samples: Int16Array, sampleRate: number): Uint8Array {
  const dataBytes = samples.length * 2
  const out = Buffer.alloc(44 + dataBytes)
  out.write("RIFF", 0, "ascii")
  out.writeUInt32LE(36 + dataBytes, 4)
  out.write("WAVE", 8, "ascii")
  out.write("fmt ", 12, "ascii")
  out.writeUInt32LE(16, 16)
  out.writeUInt16LE(1, 20)
  out.writeUInt16LE(1, 22)
  out.writeUInt32LE(sampleRate, 24)
  out.writeUInt32LE(sampleRate * 2, 28)
  out.writeUInt16LE(2, 32)
  out.writeUInt16LE(16, 34)
  out.write("data", 36, "ascii")
  out.writeUInt32LE(dataBytes, 40)
  for (let index = 0; index < samples.length; index += 1) out.writeInt16LE(samples[index] ?? 0, 44 + index * 2)
  return new Uint8Array(out.buffer, out.byteOffset, out.byteLength)
}

function quantizeInt16(count: number, fn: (time: number, index: number) => number): Int16Array {
  const out = new Int16Array(count)
  for (let index = 0; index < count; index += 1) {
    const value = Math.max(-1, Math.min(1, fn(index / FEATURE_SAMPLE_RATE, index)))
    out[index] = Math.max(-32768, Math.min(32767, Math.round(value * 32767)))
  }
  return out
}

const written: Record<string, { path: string; sha256: string; bytes: number }> = {}

function writeFixture(name: string, value: unknown): void {
  const text = JSON.stringify(value, null, 2) + NL
  writeFileSync(join(fixturesDir, name), text, "utf8")
  written[name] = { path: "rust/fixtures/" + name, sha256: sha256Hex(text), bytes: Buffer.byteLength(text, "utf8") }
  console.log("wrote " + name + " (" + written[name].bytes + " bytes, " + written[name].sha256.slice(0, 12) + ")")
}

mkdirSync(fixturesDir, { recursive: true })

// ---------------------------------------------------------------- 1. wav_and_fbank
const clipSilenceSine = quantizeInt16(16000, (t) => {
  if (t < 0.25 || t >= 0.85) return 0
  const envelope = Math.min(1, (t - 0.25) / 0.02, (0.85 - t) / 0.02)
  return envelope * (0.35 * Math.sin(2 * Math.PI * 440 * t)
    + 0.18 * Math.sin(2 * Math.PI * 880 * t)
    + 0.08 * Math.sin(2 * Math.PI * 1320 * t))
})
const clipPulses = quantizeInt16(8000, (t) => {
  if (t < 0.1) return 0.4 * Math.sin(2 * Math.PI * 300 * t)
  if (t < 0.2) return 0
  if (t < 0.3) return 0.25 * Math.sin(2 * Math.PI * 600 * t)
  if (t < 0.4) return 0
  return 0.15 * Math.sin(2 * Math.PI * 1200 * t)
})

function wavClip(name: string, description: string, pcm: Int16Array) {
  const wav = encodeInt16Wav(pcm, FEATURE_SAMPLE_RATE)
  const decoded = decodeWave(wav)
  const features = logMel(decoded.samples, decoded.sampleRate)
  return {
    name,
    description,
    wavBase64: toBase64(wav),
    wavSha256: sha256Hex(wav),
    sampleRate: decoded.sampleRate,
    seconds: round(decoded.seconds, 9),
    sampleCount: decoded.samples.length,
    samples: roundAll(decoded.samples),
    logMel: { frames: features.frames, featureDim: FEATURE_DIM, layout: "frame-major", values: roundAll(features.data) },
    _rawLogMel: features,
  }
}

const clipA = wavClip("silence_and_sine", "0.25s silence, 0.6s harmonic sine tone with short ramps, 0.15s silence", clipSilenceSine)
const clipB = wavClip("multi_frequency_pulses", "Alternating 300/600/1200 Hz pulses separated by 0.1s silence", clipPulses)
const lfrM = 5
const lfrA = lfr(clipA._rawLogMel.data, clipA._rawLogMel.frames, lfrM)
const meanInput = clipA._rawLogMel.data.slice(0, FEATURE_DIM * 2)
const means = new Float32Array(FEATURE_DIM)
const meanScales = new Float32Array(FEATURE_DIM)
for (let index = 0; index < FEATURE_DIM; index += 1) {
  means[index] = ((index % 13) - 6) * 0.05
  meanScales[index] = 1 + (index % 5) * 0.1
}
const meanOutput = Float32Array.from(meanInput)
applyMeanScale(meanOutput, means, meanScales)
const lfrDim = FEATURE_DIM * lfrM
const shiftInput = lfrA.slice(0, lfrDim)
const shifts = new Float32Array(lfrDim)
const shiftScales = new Float32Array(lfrDim)
for (let index = 0; index < lfrDim; index += 1) {
  shifts[index] = -((index % 17) * 0.01)
  shiftScales[index] = 0.9 + (index % 7) * 0.02
}
const shiftOutput = Float32Array.from(shiftInput)
applyShiftScale(shiftOutput, shifts, shiftScales)

writeFixture("wav_and_fbank.json", {
  description: "Deterministic 16 kHz PCM16 WAV clips decoded by src/runtime/wav.ts, with logMel/lfr/applyMeanScale/applyShiftScale outputs from src/vad/fbank.ts.",
  featureSampleRate: FEATURE_SAMPLE_RATE,
  featureDim: FEATURE_DIM,
  lfrM,
  clips: [
    { name: clipA.name, description: clipA.description, wavBase64: clipA.wavBase64, wavSha256: clipA.wavSha256, sampleRate: clipA.sampleRate, seconds: clipA.seconds, sampleCount: clipA.sampleCount, samples: clipA.samples, logMel: clipA.logMel },
    { name: clipB.name, description: clipB.description, wavBase64: clipB.wavBase64, wavSha256: clipB.wavSha256, sampleRate: clipB.sampleRate, seconds: clipB.seconds, sampleCount: clipB.sampleCount, samples: clipB.samples, logMel: clipB.logMel },
  ],
  lfr: {
    appliedTo: clipA.name,
    lfrM,
    frames: clipA._rawLogMel.frames,
    frameDim: lfrDim,
    layout: "frame-major",
    values: roundAll(lfrA),
  },
  applyMeanScale: {
    appliedTo: clipA.name + " first 2 logMel frames",
    dim: FEATURE_DIM,
    input: roundAll(meanInput),
    means: roundAll(means),
    scales: roundAll(meanScales),
    output: roundAll(meanOutput),
  },
  applyShiftScale: {
    appliedTo: clipA.name + " first 1 lfr frame",
    dim: lfrDim,
    input: roundAll(shiftInput),
    shift: roundAll(shifts),
    scales: roundAll(shiftScales),
    output: roundAll(shiftOutput),
  },
})

// ---------------------------------------------------------------- 2. chunking_and_health
const xasrPolicy = MODELS.find((model) => model.id === "multi-xasr").chunking
const funasrPolicy = MODELS.find((model) => model.id === "multi-funasr").chunking
const SR = 16000

function planCase(name: string, input: Record<string, unknown>, findCut?: (from: number, to: number) => number) {
  const result = planBlocks({ ...input, findCut })
  return { name, input: { totalSamples: input.totalSamples, sampleRate: input.sampleRate, segments: input.segments, policy: input.policy }, findCut: findCut === undefined ? null : "from + floor((to - from) / 3)", blocks: result }
}

const chunkingCases = [
  planCase("fits_target_window", { totalSamples: 16000, sampleRate: SR, segments: [{ start: 0, end: 16000 }], policy: xasrPolicy }),
  planCase("packs_segments_into_windows", { totalSamples: 1280000, sampleRate: SR, segments: [{ start: 0, end: 480000 }, { start: 512000, end: 1040000 }], policy: funasrPolicy }),
  planCase("custom_find_cut", { totalSamples: 720000, sampleRate: SR, segments: [{ start: 0, end: 720000 }], policy: funasrPolicy }, (from, to) => from + Math.floor((to - from) / 3)),
  planCase("empty_recording", { totalSamples: 0, sampleRate: SR, segments: [], policy: funasrPolicy }),
  planCase("tail_merge", { totalSamples: 176000, sampleRate: SR, segments: [{ start: 0, end: 144000 }, { start: 160000, end: 176000 }], policy: funasrPolicy }),
  planCase("no_segments_whole_recording", { totalSamples: 400000, sampleRate: SR, segments: [], policy: funasrPolicy }),
]

const cutSamples = new Float32Array(8000)
for (let index = 0; index < cutSamples.length; index += 1) {
  cutSamples[index] = index >= 3000 && index < 4600 ? 0 : 0.4 * Math.sin((2 * Math.PI * 220 * index) / SR)
}
const cutCases = [
  { from: 1000, to: 7000, window: 1600, cut: quietestCut(cutSamples, 1000, 7000, 1600) },
  { from: 0, to: 8000, window: CUT_WINDOW_SAMPLES, cut: quietestCut(cutSamples, 0, 8000, CUT_WINDOW_SAMPLES) },
  { from: 7900, to: 7900, window: CUT_WINDOW_SAMPLES, cut: quietestCut(cutSamples, 7900, 7900, CUT_WINDOW_SAMPLES) },
  { from: -100, to: 100000, window: CUT_WINDOW_SAMPLES, cut: quietestCut(cutSamples, -100, 100000, CUT_WINDOW_SAMPLES) },
]

function hardCapCase(name: string, blocks: Array<{ start: number; end: number }>, policy: unknown, modelId: string) {
  try {
    assertWithinHardCap(blocks, SR, policy, modelId)
    return { name, blocks, policy, modelId, accepted: true, error: null }
  } catch (error) {
    return { name, blocks, policy, modelId, accepted: false, error: error instanceof Error ? error.message : String(error) }
  }
}

const hardCapCases = [
  hardCapCase("within_hard_cap", [{ start: 0, end: 160000 }], funasrPolicy, "multi-funasr"),
  hardCapCase("exceeds_hard_cap", [{ start: 0, end: 336000 }], funasrPolicy, "multi-funasr"),
  hardCapCase("xasr_cap_boundary", [{ start: 0, end: 608001 }], xasrPolicy, "multi-xasr"),
]

const sanitizeCases = [
  { input: "<sil>你好<unk>世界", output: sanitize("<sil>你好<unk>世界") },
  { input: "language Chinese<asr_text>今天天气不错", output: sanitize("language Chinese<asr_text>今天天气不错") },
  { input: "prefix<asr_text>正文", output: sanitize("prefix<asr_text>正文") },
  { input: "  multiple   spaces\tand\ttabs  ", output: sanitize("  multiple   spaces\tand\ttabs  ") },
  { input: "<noise><noise-token>纯控制token", output: sanitize("<noise><noise-token>纯控制token") },
]
const trimCases = ["好。", "可以，", "没问题。", "没问题了。", "今天天气好。", "ok.", "hello.", "   ", "……"].map((input) => ({
  input,
  contentLength: contentLength(input),
  output: trimShortTrailingMarks(input),
}))
const repeatedUnit = "这是一个重复退化的转录文本"
const healthCases = [
  { name: "normal", input: { text: "今天天气不错，我们去公园散步吧。", audioSeconds: 5, speechSeconds: 4 } },
  { name: "short_clip_under_judged", input: { text: "好", audioSeconds: 2, speechSeconds: 2 } },
  { name: "short_speech_empty", input: { text: "", audioSeconds: 2, speechSeconds: 2 } },
  { name: "empty_for_detected_speech", input: { text: "", audioSeconds: 5, speechSeconds: 4 } },
  { name: "speech_seconds_defaults_to_audio", input: { text: "", audioSeconds: 4 } },
  { name: "control_tokens_only", input: { text: "<sil><unk><sil>", audioSeconds: 5, speechSeconds: 4 } },
  { name: "leaked_language_word", input: { text: "language", audioSeconds: 5, speechSeconds: 4 } },
  { name: "qwen_prefix_stripped", input: { text: "language Chinese<asr_text>语言前缀剥离之后今天天气非常不错。", audioSeconds: 5, speechSeconds: 4 } },
  { name: "density_drop", input: { text: "嗯", audioSeconds: 10, speechSeconds: 8 } },
  { name: "repetition_loop", input: { text: repeatedUnit.repeat(6), audioSeconds: 10, speechSeconds: 8 } },
].map((item) => ({ ...item, result: checkTranscript(item.input) }))

const mergedExtra = mergeHotwords(["执行", "Custom Term", "  spaced  ", "", "custom term", "Rust"])
const topTen = mergeHotwords([]).slice(0, 10)
writeFixture("chunking_and_health.json", {
  description: "Golden input/output pairs for src/chunking.ts, src/health.ts and src/hotwords.ts.",
  chunking: {
    cutWindowSamples: CUT_WINDOW_SAMPLES,
    policies: { "multi-xasr": xasrPolicy, "multi-funasr": funasrPolicy },
    planBlocksCases: chunkingCases,
    quietestCut: {
      samplesSpec: { sampleCount: 8000, toneHz: 220, toneAmplitude: 0.4, silenceRange: [3000, 4600] },
      samplesF32Base64: toBase64(new Uint8Array(cutSamples.buffer, cutSamples.byteOffset, cutSamples.byteLength)),
      cases: cutCases,
    },
    assertWithinHardCapCases: hardCapCases,
  },
  health: {
    punctuatedFromChars: PUNCTUATED_FROM_CHARS,
    sanitizeCases,
    trimShortTrailingMarksCases: trimCases,
    checkTranscriptCases: healthCases,
  },
  hotwords: {
    builtinCount: BUILTIN_HOTWORDS.length,
    builtinHotwords: BUILTIN_HOTWORDS,
    hotwordConfigLimit: HOTWORD_CONFIG_LIMIT,
    hotwordCpuPromptTerms: HOTWORD_CPU_PROMPT_TERMS,
    mergeNoExtra: mergeHotwords([]),
    mergeExtraInput: ["执行", "Custom Term", "  spaced  ", "", "custom term", "Rust"],
    mergeExtra: mergedExtra,
    phrasesCases: [
      { terms: ["a/b", "c", "d/e", "f"], output: phrasesFor(["a/b", "c", "d/e", "f"]) },
      { terms: topTen, output: phrasesFor(topTen) },
    ],
    promptCases: [
      { terms: ["甲", "乙", "丙"], limit: 2, output: promptFor(["甲", "乙", "丙"], 2) },
      { terms: topTen, limit: HOTWORD_CPU_PROMPT_TERMS, output: promptFor(topTen, HOTWORD_CPU_PROMPT_TERMS) },
    ],
  },
})

// ---------------------------------------------------------------- 3. vad_energy
function vadClip(name: string, seconds: number, parts: Array<{ start: number; end: number; freq?: number; amplitude?: number }>) {
  const count = Math.round(seconds * SR)
  const pcm = new Int16Array(count)
  for (let index = 0; index < count; index += 1) {
    const part = parts.find((item) => index >= item.start && index < item.end)
    const value = part === undefined || part.freq === undefined || part.amplitude === undefined
      ? 0
      : part.amplitude * Math.sin((2 * Math.PI * part.freq * index) / SR)
    pcm[index] = Math.max(-32768, Math.min(32767, Math.round(value * 32767)))
  }
  const wav = encodeInt16Wav(pcm, SR)
  const decoded = decodeWave(wav)
  const variants = [
    { name: "default", options: {} },
    { name: "short_gap", options: { minGapSeconds: 0.2 } },
    { name: "long_gap", options: { minGapSeconds: 0.8 } },
    { name: "min_speech_0_6", options: { minSpeechSeconds: 0.6 } },
  ].map((variant) => ({
    name: variant.name,
    options: variant.options,
    segments: detectSpeech(decoded.samples, decoded.sampleRate, variant.options),
  }))
  return {
    name,
    seconds,
    sampleCount: decoded.samples.length,
    wavBase64: toBase64(wav),
    wavSha256: sha256Hex(wav),
    segmentsWithDefaultOptions: detectSpeech(decoded.samples, decoded.sampleRate),
    variants,
  }
}

writeFixture("vad_energy.json", {
  description: "Energy VAD (src/vad.ts detectSpeech) segments on deterministic mixed speech/silence WAV clips.",
  frameSamples: FRAME_SAMPLES,
  sampleRate: SR,
  defaults: { minSpeechSeconds: 0.2, minGapSeconds: 0.5, thresholdRatio: 0.18, absoluteFloor: 0.004 },
  clips: [
    vadClip("short_gap_merges", 2.2, [
      { start: 0, end: 4800 },
      { start: 4800, end: 14400, freq: 300, amplitude: 0.3 },
      { start: 14400, end: 20800 },
      { start: 20800, end: 28800, freq: 600, amplitude: 0.2 },
      { start: 28800, end: 35200 },
    ]),
    vadClip("long_gap_splits", 3.0, [
      { start: 0, end: 4800 },
      { start: 4800, end: 14400, freq: 300, amplitude: 0.3 },
      { start: 14400, end: 27200 },
      { start: 27200, end: 35200, freq: 250, amplitude: 0.25 },
      { start: 35200, end: 48000 },
    ]),
  ],
})

// ---------------------------------------------------------------- 4. protocol_and_state
const longDataRoot = "/data/dsh-speech-to-text/very/long/profile-directory-used-for-endpoint-fallback"
const endpointCases = [
  { dataRoot: "/data/dsh-speech", providerId: "multi-xasr", platform: "linux" },
  { dataRoot: "/data/dsh-speech", providerId: "multi-xasr", platform: "darwin" },
  { dataRoot: "/data/dsh-speech", providerId: "multi-xasr", platform: "win32" },
  { dataRoot: "/data/dsh-speech", providerId: "multi:gpu/qwen", platform: "linux" },
  { dataRoot: longDataRoot, providerId: "multi-gpu-qwen3-1.7b-bf16", platform: "linux" },
  { dataRoot: longDataRoot, providerId: "multi-gpu-qwen3-1.7b-bf16", platform: "darwin" },
].map((item) => ({ ...item, endpoint: engineEndpoint(item.dataRoot, item.providerId, item.platform as NodeJS.Platform) }))

const messageSamples = {
  hello: { type: "hello", id: 1, token: "tok-abc", protocol: 1, clientId: "client-1", role: "plugin" },
  status: { type: "status", id: 2 },
  prepare: { type: "prepare", id: 3 },
  cancel: { type: "cancel", id: 4 },
  unload: { type: "unload", id: 5 },
  subscribe: { type: "subscribe", id: 6 },
  shutdown: { type: "shutdown", id: 7 },
  transcribe: { type: "transcribe", id: 8, audio: "UklGRg==", language: "zh", hotwords: ["热词", "Rust"] },
  responseOk: { type: "response", id: 8, ok: true, result: { text: "你好", audioSeconds: 1.25, inferenceSeconds: 0.5 } },
  responseError: { type: "response", id: 8, ok: false, error: { message: "boom", code: "insufficient-vram" } },
  eventState: { type: "event", event: "state", data: { busy: false, preparing: false } },
  helloResult: { protocol: 1, providerId: "multi-xasr", engineVersion: "0.4.0-alpha.1", capabilities: ["transcribe", "prepare"] },
  statusResult: { providerId: "multi-xasr", preparation: { state: "ready" }, busy: false, preparing: false },
  transcribeResult: { text: "你好", audioSeconds: 1.25, inferenceSeconds: 0.5 },
}
const messageFixtures: Record<string, unknown> = {}
for (const [name, value] of Object.entries(messageSamples)) {
  const encoded = encodeMessage(value)
  const decoded = decodeMessages<unknown>(encoded)
  messageFixtures[name] = { value, canonicalJson: JSON.stringify(value), encodedLine: encoded, decodedMessages: decoded.messages, rest: decoded.rest }
}

const partialLine = encodeMessage(messageSamples.transcribe).slice(0, 30)
const joinedStream = encodeMessage(messageSamples.hello) + NL + encodeMessage(messageSamples.status) + encodeMessage(messageSamples.responseOk) + partialLine
const line1Length = encodeMessage(messageSamples.hello).length
const line2End = line1Length + 1 + encodeMessage(messageSamples.status).length
const streamSplits = [0, 5, line1Length, line1Length + 1, line2End, line2End + 5, joinedStream.length - partialLine.length, joinedStream.length]
const streamCases = streamSplits.map((split) => {
  const decoded = decodeMessages(joinedStream.slice(0, split))
  return { split, messages: decoded.messages, rest: decoded.rest }
})
const fullStream = decodeMessages(joinedStream)
const emptyLineStream = decodeMessages(NL + NL + NL)

const sharedDefault = defaultSharedConfig("/data/dsh-speech")
const pluginConfig = ConfigSchema({
  enabledModels: ["multi-xasr", "multi-funasr"],
  dataRoot: "/data/dsh-speech",
  releaseBaseUrl: "https://example.invalid/releases/download/models-v1",
  lockFile: "/home/test/.dsh/speech-multi-lock.json",
  deviceTier: "standard",
  threads: 6,
  hotwords: ["热词", "custom"],
  hotwordsEnabled: true,
  hotwordsModels: ["funasr"],
  buildJobs: 4,
  keepAliveSeconds: 0,
  gpuEnabled: true,
  mimoEnabled: false,
  gpuLocalRoot: "/data/models/gpu",
  gpuVramOverrideBytes: 8000000000,
  mimoLocalRoot: "/data/models/mimo",
})
const sharedFromPlugin = sharedConfigFromPlugin(pluginConfig)
const sharedToConfigResult = sharedToConfig(sharedDefault)
const pluginOnlyKeysExcluded = ["enabledModels", "lockFile", "hotwords", "hotwordsEnabled", "hotwordsModels", "schemaVersion"]
  .every((key) => !(key in (sharedFromPlugin as unknown as Record<string, unknown>)))

const scratch = mkdtempSync(join(tmpdir(), "dsh-speech-golden-"))
try {
  const ledgerRoot = join(scratch, "ledger")
  const ledgerEntries = [
    { id: "111111111111111111111111", providerId: "multi-gpu-qwen3-06b-q8", bytes: 2010000000, pid: 1, startedAt: 1700000000000 },
    { id: "222222222222222222222222", providerId: "multi-gpu-cohere2-q8", bytes: 3360000000, pid: 999999, startedAt: 1700000001000 },
    { id: "333333333333333333333333", providerId: "multi-mimo-q6", bytes: 7700000000, pid: 1, startedAt: 1700000002000 },
  ]
  await writeJsonState(vramLedgerPath(ledgerRoot), { version: 1, entries: ledgerEntries })
  const liveReservations = await readVramReservations(ledgerRoot)
  if (liveReservations.length !== 2) throw new Error("expected 2 live ledger entries, got " + liveReservations.length)
  const precheckInsufficient = await precheckVram(ledgerRoot, "multi-gpu-cohere2-q8", 3360000000, 12000000000)
  const precheckSameProvider = await precheckVram(ledgerRoot, "multi-gpu-qwen3-06b-q8", 2010000000, 12000000000)
  const reservationOfQwen = await vramReservationOf(ledgerRoot, "multi-gpu-qwen3-06b-q8")
  const liveOnly = ledgerEntries.filter((entry) => entry.pid === 1)
  const insufficientWithHolders = new InsufficientVramError("multi-gpu-cohere2-q8", 3360000000, 2290000000, [liveOnly[0], liveOnly[1]]).message
  const insufficientNoHolders = new InsufficientVramError("multi-gpu-cohere2-q8", 3360000000, 2290000000, []).message

  const reserveRoot = join(scratch, "reserve")
  const reserved = await reserveVram(reserveRoot, { providerId: "multi-gpu-qwen3-06b-q8", bytes: 1500000000, capacityBytes: 2000000000, pid: 1 })
  let reserveOverflow: string | null = null
  try {
    await reserveVram(reserveRoot, { providerId: "multi-gpu-cohere2-q8", bytes: 1000000000, capacityBytes: 2000000000, pid: 1 })
  } catch (error) {
    reserveOverflow = error instanceof Error ? error.message : String(error)
  }
  let reserveInvalidBytes: string | null = null
  try {
    await reserveVram(reserveRoot, { providerId: "multi-xasr", bytes: 0, capacityBytes: 2000000000, pid: 1 })
  } catch (error) {
    reserveInvalidBytes = error instanceof Error ? error.message : String(error)
  }
  let reserveInvalidCapacity: string | null = null
  try {
    await reserveVram(reserveRoot, { providerId: "multi-xasr", bytes: 1, capacityBytes: 0, pid: 1 })
  } catch (error) {
    reserveInvalidCapacity = error instanceof Error ? error.message : String(error)
  }
  await releaseVram(reserveRoot, "multi-gpu-qwen3-06b-q8", 1)
  const afterRelease = await readVramReservations(reserveRoot)

  const selectionRoot = join(scratch, "selection")
  await writeJsonState(vramLedgerPath(selectionRoot), { version: 1, entries: ledgerEntries })
  const switchInsufficient = await switchSelection({
    dataRoot: selectionRoot,
    clientId: "ime-main",
    role: "ime",
    providerId: "multi-gpu-cohere2-q8",
    gpu: { requiredBytes: 3360000000, capacityBytes: 12000000000 },
  })
  const switchFits = await switchSelection({
    dataRoot: selectionRoot,
    clientId: "plugin-main",
    role: "plugin",
    providerId: "multi-gpu-qwen3-06b-q8",
    gpu: { requiredBytes: 2010000000, capacityBytes: 12000000000 },
  })
  const selectionEntries = (await readSelections(selectionRoot))
    .map((entry) => ({ clientId: entry.clientId, role: entry.role, providerId: entry.providerId }))
    .sort((left, right) => left.clientId.localeCompare(right.clientId))
  const cohereHolders = (await selectionHolders(selectionRoot, "multi-gpu-cohere2-q8"))
    .map((entry) => ({ clientId: entry.clientId, role: entry.role, providerId: entry.providerId }))
  const releasedEntry = await releaseSelection(selectionRoot, "ime-main")
  const selectionAfterRelease = (await readSelections(selectionRoot))
    .map((entry) => ({ clientId: entry.clientId, role: entry.role, providerId: entry.providerId }))
    .sort((left, right) => left.clientId.localeCompare(right.clientId))

  writeFixture("protocol_and_state.json", {
    description: "Golden protocol and persisted-state samples from src/engine/{protocol,shared-config,gpu-ledger,selection}.ts.",
    engineProtocolVersion: ENGINE_PROTOCOL_VERSION,
    endpoints: endpointCases,
    messages: messageFixtures,
    stream: {
      partialLength: partialLine.length,
      joined: joinedStream,
      splits: streamCases,
      full: { messages: fullStream.messages, rest: fullStream.rest },
      emptyLines: { messages: emptyLineStream.messages, rest: emptyLineStream.rest },
    },
    sharedConfig: {
      version: SHARED_CONFIG_VERSION,
      pathForDataRoot: { dataRoot: "/data/dsh-speech", path: sharedConfigPath("/data/dsh-speech") },
      hostFacts: { cpus: cpus().length, totalMemBytes: totalmem() },
      default: sharedDefault,
      fromPlugin: sharedFromPlugin,
      sharedToConfigSelected: {
        dataRoot: sharedToConfigResult.dataRoot,
        enabledModels: sharedToConfigResult.enabledModels,
        hotwords: sharedToConfigResult.hotwords,
        hotwordsEnabled: sharedToConfigResult.hotwordsEnabled,
        hotwordsModels: sharedToConfigResult.hotwordsModels,
      },
      pluginOnlyKeysExcluded,
    },
    vramLedger: {
      stateDirectoryForDataRoot: gpuStateDirectory("/data/dsh-speech"),
      ledgerPathForDataRoot: vramLedgerPath("/data/dsh-speech"),
      seededEntries: ledgerEntries,
      liveReservations,
      precheck: {
        insufficientForCohere2Q8: precheckInsufficient,
        fitsSameProvider: precheckSameProvider,
      },
      reservationOfQwen06bQ8: reservationOfQwen ?? null,
      errorMessages: { insufficientWithHolders, insufficientNoHolders },
      reserveFlow: {
        reserved: { providerId: reserved.entry.providerId, bytes: reserved.entry.bytes, pid: reserved.entry.pid },
        overflowError: reserveOverflow,
        invalidBytesError: reserveInvalidBytes,
        invalidCapacityError: reserveInvalidCapacity,
        afterRelease,
      },
    },
    selection: {
      pathForDataRoot: selectionFilePath("/data/dsh-speech"),
      switchInsufficient,
      switchFits,
      entriesAfterSwitches: selectionEntries,
      holdersOfCohere2Q8: cohereHolders,
      releasedEntry: releasedEntry === undefined ? null : { clientId: releasedEntry.clientId, role: releasedEntry.role, providerId: releasedEntry.providerId },
      entriesAfterRelease: selectionAfterRelease,
    },
  })
} finally {
  rmSync(scratch, { recursive: true, force: true })
}

// ---------------------------------------------------------------- 5. remote_adpcm_and_frames
function adpcmCase(name: string, steps: Array<{ reset?: { predictor: number; stepIndex: number }; bytesHex: string }>) {
  const decoder = new AdpcmDecoder()
  const out = steps.map((step) => {
    if (step.reset !== undefined) decoder.reset(step.reset.predictor, step.reset.stepIndex)
    const samples = decoder.decode(Uint8Array.from(hexBytes(step.bytesHex)))
    return { reset: step.reset ?? null, bytesHex: step.bytesHex, samples: Array.from(samples) }
  })
  return { name, steps: out }
}

function patternBytes(count: number): string {
  let out = ""
  for (let index = 0; index < count; index += 1) out += ((index * 7 + 3) % 256).toString(16).padStart(2, "0")
  return out
}

const accumulatorScenarios = [
  { name: "announced_247_notification_128", frameSize: 247, steps: [{ bytesHex: patternBytes(128) }, { bytesHex: patternBytes(128) }] },
  { name: "frame_size_4_odd_remainder", frameSize: 4, steps: [{ bytesHex: patternBytes(10) }] },
  { name: "frame_size_3_partial_then_complete", frameSize: 3, steps: [{ bytesHex: "01" }, { bytesHex: "02" }, { bytesHex: "03040506" }] },
  { name: "invalid_frame_size_zero", frameSize: 0, steps: [{ bytesHex: "0102" }] },
  { name: "invalid_frame_size_513", frameSize: 513, steps: [{ bytesHex: "0102" }] },
]
const accumulatorResults = accumulatorScenarios.map((scenario) => {
  const accumulator = new FrameAccumulator()
  const steps = scenario.steps.map((step) => {
    const bytes = Uint8Array.from(hexBytes(step.bytesHex))
    const chunks = accumulator.append(bytes, scenario.frameSize)
    return { bytesHex: step.bytesHex, chunksHex: chunks.map(toHex), pendingBytes: accumulator.pendingBytes }
  })
  return { name: scenario.name, frameSize: scenario.frameSize, steps }
})
const resetAccumulator = new FrameAccumulator()
const resetBefore = resetAccumulator.append(Uint8Array.from(hexBytes("01")), 10)
const resetPendingBefore = resetAccumulator.pendingBytes
resetAccumulator.reset()
const resetPendingAfter = resetAccumulator.pendingBytes
const resetAfterClear = resetAccumulator.append(Uint8Array.from(hexBytes("0203")), 10).map(toHex)

const capabilityCases = [
  "0b010003030078",
  "0b0100010300f7",
  "0b010001030000",
  "0b0100",
  "0a010003030078",
  "0b00ff03030078",
].map((inputHex) => ({ inputHex, result: parseCapabilities(Uint8Array.from(hexBytes(inputHex))) }))

const controlCases = [
  { inputHex: "0401022a", layout: "reference" },
  { inputHex: "0001", layout: "reference" },
  { inputHex: "0a000000010205", layout: "reference" },
  { inputHex: "0a000000fffe05", layout: "reference" },
  { inputHex: "77", layout: "reference" },
  { inputHex: "", layout: "reference" },
  { inputHex: "0501022a", layout: "custom" },
  { inputHex: "0103", layout: "custom" },
].map((item) => {
  const layout = item.layout === "custom"
    ? { startOpcode: 0x05, stopOpcode: 0x01, startEpisodeOffset: 3, stopEpisodeOffset: 1 }
    : REFERENCE_CONTROL_LAYOUT
  return { ...item, dataLength: hexBytes(item.inputHex).length, event: parseControl(Uint8Array.from(hexBytes(item.inputHex)), layout) }
})

const keysOfCases = [
  { dataHex: "4100", reportId: null },
  { dataHex: "42004300", reportId: null },
  { dataHex: "0000", reportId: null },
  { dataHex: "024100", reportId: null },
  { dataHex: "4100", reportId: 2 },
  { dataHex: "02", reportId: null },
  { dataHex: "01410000", reportId: 1 },
  { dataHex: "05", reportId: null },
  { dataHex: "0105", reportId: null },
  { dataHex: "010507", reportId: null },
  { dataHex: "0708", reportId: null },
  { dataHex: "0507", reportId: null },
  { dataHex: "2000", reportId: null },
  { dataHex: "8900", reportId: null },
  { dataHex: "9e01", reportId: null },
  { dataHex: "41004200", reportId: null },
  { dataHex: "4100", reportId: 1 },
].map((item) => ({
  input: { dataHex: item.dataHex, reportId: item.reportId },
  keys: Array.from(item.reportId === null
    ? keysOf(Uint8Array.from(hexBytes(item.dataHex)))
    : keysOf(Uint8Array.from(hexBytes(item.dataHex)), item.reportId)),
}))

const edgeCases = [
  { previous: ["ok", "up"], next: ["up", "down"] },
  { previous: ["ok"], next: ["ok"] },
  { previous: [], next: ["ok"] },
  { previous: ["ok", "mute"], next: [] },
].map((item) => ({
  previous: item.previous,
  next: item.next,
  edges: edgesOf(new Set(item.previous), new Set(item.next)),
}))

const classifierCases: Array<{ length: number; frameSize: number | null; expected: string }> = []
for (const frameSize of [null, 5, 120, 247] as Array<number | null>) {
  for (const length of [0, 1, 5, 6, 14, 15]) {
    const data = new Uint8Array(length)
    classifierCases.push({ length, frameSize, expected: classifyFrame(data, frameSize) })
  }
}

const addressCases = ["AA:BB:CC:DD:EE:FF", "aa-bb-cc-dd-ee-ff", "aabbccddeeff", "AA:BB:CC:DD:EE", "AA:BB:CC:DD:EE:FF:00", "zz", null].map((input) => ({
  input,
  normalized: normalizeAddress(input as string | null),
}))
const belongsCases = [
  { selected: "AA:BB:CC:DD:EE:FF", source: null },
  { selected: "AA:BB:CC:DD:EE:FF", source: { address: "aa:bb:cc:dd:ee:ff" } },
  { selected: "AA:BB:CC:DD:EE:FF", source: { address: "11:22:33:44:55:66" } },
  { selected: "AA:BB:CC:DD:EE:FF", source: { address: "not-an-address" } },
  { selected: "not-an-address", source: { address: "not-an-address" } },
  { selected: "AA-BB-CC-DD-EE-FF", source: { address: "aabbccddeeff" } },
].map((item) => ({
  selected: item.selected,
  source: item.source,
  belongs: frameBelongsTo(item.selected, item.source === null ? undefined : item.source),
}))

writeFixture("remote_adpcm_and_frames.json", {
  description: "Golden G9N9N/ATVV/ADPCM/frame-classifier/device-assignment samples from ime/remote/host/{devices,core}.",
  atvvConstants: { ATVV, OP, REFERENCE_CONTROL_LAYOUT },
  adpcm: {
    decodeCases: [
      adpcmCase("fresh_decoder", [{ bytesHex: "00117f80f0ff" }]),
      adpcmCase("reset_state", [{ reset: { predictor: 1000, stepIndex: 20 }, bytesHex: "123456789abc" }]),
      adpcmCase("state_carries_across_frames", [
        { bytesHex: "00112233" },
        { bytesHex: "44556677" },
        { reset: { predictor: 0, stepIndex: 0 }, bytesHex: "8899aabb" },
      ]),
      adpcmCase("clamp_reset_arguments", [{ reset: { predictor: 40000, stepIndex: 200 }, bytesHex: "777777" }]),
      adpcmCase("clamp_low_reset_arguments", [{ reset: { predictor: -40000, stepIndex: -5 }, bytesHex: "000000" }]),
      adpcmCase("walk_step_index_up", [{ bytesHex: "77777777" }]),
      adpcmCase("walk_step_index_down", [{ reset: { predictor: 0, stepIndex: 88 }, bytesHex: "00000000" }]),
    ],
    frameAccumulator: {
      scenarios: accumulatorResults,
      resetScenario: {
        beforeChunks: resetBefore.map(toHex),
        pendingBeforeReset: resetPendingBefore,
        pendingAfterReset: resetPendingAfter,
        afterClearChunks: resetAfterClear,
      },
    },
  },
  atvv: {
    frames: {
      capabilities: toHex(getCapabilitiesFrame()),
      openV1: toHex(microphoneOpenFrame(0x0100)),
      openV0DefaultCodec: toHex(microphoneOpenFrame(0x00ff)),
      openV0Codec1: toHex(microphoneOpenFrame(0x00ff, 0x01)),
      closeV1: toHex(microphoneCloseFrame(0x0100, 0x2a)),
      closeV1Wrap: toHex(microphoneCloseFrame(0x0100, 0x12a)),
      closeV0: toHex(microphoneCloseFrame(0x00ff, 0x2a)),
      extendV1: toHex(microphoneExtendFrame(0x0100, 0x2a)),
      extendV0: microphoneExtendFrame(0x00ff, 0x2a),
    },
    capabilityCases,
    controlCases,
  },
  g9n9n: {
    keys: KEYS,
    usage: USAGE,
    indexedUsage: INDEXED_USAGE,
    keysOfCases,
    edgesOfCases: edgeCases,
  },
  frameClassifier: { maxControlBytes: MAX_CONTROL_BYTES, cases: classifierCases },
  deviceAssignment: { addressCases, belongsCases },
})

// ---------------------------------------------------------------- 6. remote_chords_and_hotkeys
const chordInputs = [
  "Ctrl+Shift+Space",
  "Control+Alt+Delete",
  "Option+Cmd+KeyA",
  "Win+Shift+S",
  "Super+Space",
  "Shift+Enter",
  "MediaPlayPause",
  "AudioVolumeUp",
  "F13",
  "F24",
  "Ctrl+F1",
  "f13",
  "Ctrl+Numpad5",
  "Numpad5",
  "Ctrl+/",
  "/",
  "Ctrl+Comma",
  "Ctrl+Backquote",
  "Ctrl+Minus",
  "Ctrl+Equal",
  "Ctrl+Semicolon",
  "Ctrl+Quote",
  "Ctrl+BracketLeft",
  "Ctrl+BracketRight",
  "Ctrl+Backslash",
  "Ctrl+ArrowUp",
  "ArrowUp",
  "Up",
  "Ctrl+MediaStop",
  "Ctrl+MediaPlayPause",
  "Ctrl+space",
  "Ctrl+Enter",
  "Ctrl+KeyA",
  "Ctrl+A",
  "Ctrl+1",
  "Ctrl+Digit1",
  "Ctrl+Control+Space",
  "Ctrl+numpadadd",
  "Ctrl+NumpadEnter",
  "",
  "   ",
  "Ctrl+",
  "Ctrl+Shift",
  "KeyA",
  "Ctrl+Foo",
  "Alt+Ctrl",
  "Ctrl+PrintScreen",
  "Ctrl+Pause",
  "Ctrl+ContextMenu",
  "Ctrl+NumpadPlus",
]
const parseCases = chordInputs.map((input) => ({ input, parsed: parseChord(input) }))

const fnInputs: string[] = []
for (let number = 13; number <= 24; number += 1) fnInputs.push("F" + number)
const mediaInputs = ["MediaPlayPause", "MediaTrackNext", "MediaTrackPrevious", "MediaStop", "AudioVolumeUp", "AudioVolumeDown", "AudioVolumeMute"]
const windowsSpecInputs = [
  "Ctrl+Alt+Space", "Ctrl+Shift+Space", "F1", "F12", ...fnInputs, ...mediaInputs,
  "Ctrl+NumpadEnter", "Ctrl+NumpadDecimal", "Ctrl+Insert", "Shift+ArrowUp", "Ctrl+A",
  "Ctrl+PrintScreen", "Ctrl+Pause", "Ctrl+ContextMenu", "Alt+F4", "Cmd+Space", "Ctrl+BracketLeft",
]
const linuxSpecInputs = [
  "Ctrl+Alt+Space", "F1", "F12", ...fnInputs, ...mediaInputs,
  "Ctrl+Numpad5", "Ctrl+KeyA", "Ctrl+Slash", "Ctrl+Backquote", "ArrowUp", "Shift+Tab", "Alt+Escape",
  "Ctrl+PrintScreen", "Ctrl+Pause", "Ctrl+ContextMenu",
]
const darwinSpecInputs = [
  "Ctrl+Alt+Space", "F1", "F12", ...fnInputs, ...mediaInputs,
  "Ctrl+MediaPlayPause", "Cmd+KeyA", "Option+Shift+F13", "NumpadEnter", "Insert", "Shift+ArrowDown",
  "Ctrl+PrintScreen", "Ctrl+Pause", "Ctrl+ContextMenu",
]
const windowsSpecCases = windowsSpecInputs.map((input) => ({ input, spec: windowsHotkeySpec(input) }))
const linuxSpecCases = linuxSpecInputs.map((input) => ({ input, spec: linuxHotkeySpec(input) }))
const darwinSpecCases = darwinSpecInputs.map((input) => ({ input, spec: darwinHotkeySpec(input) }))
const dispatchCases = ["Ctrl+Alt+Space", "F13", "MediaPlayPause", "Shift+Enter"].flatMap((input) =>
  ["win32", "darwin", "linux"].map((platform) => ({ input, platform, spec: platformHotkeySpec(input, platform as NodeJS.Platform) })))

const windowsModifiers: Record<string, number> = {
  ctrl: windowsVirtualKeyCodes({ code: "KeyA", ctrl: true, alt: false, shift: false, meta: false })[0] ?? 0,
  alt: windowsVirtualKeyCodes({ code: "KeyA", ctrl: false, alt: true, shift: false, meta: false })[0] ?? 0,
  shift: windowsVirtualKeyCodes({ code: "KeyA", ctrl: false, alt: false, shift: true, meta: false })[0] ?? 0,
  meta: windowsVirtualKeyCodes({ code: "KeyA", ctrl: false, alt: false, shift: false, meta: true })[0] ?? 0,
}
const macosMedia: Record<string, string> = {}
for (const code of mediaInputs) {
  const mapping = macosKeyMapping({ code, ctrl: false, alt: false, shift: false, meta: false })
  if (mapping.kind === "media") macosMedia[code] = mapping.name
}
const macosUnsupportedCodes = Object.keys(WINDOWS_VK_CODES)
  .filter((code) => !(code in MACOS_KEY_CODES) && !(code in macosMedia))
  .sort()
const windowsUnsupportedCodes = Object.keys(MACOS_KEY_CODES)
  .filter((code) => !(code in WINDOWS_VK_CODES))
  .sort()

writeFixture("remote_chords_and_hotkeys.json", {
  description: "Golden chord grammar and three-platform hotkey mappings from ime/remote/actions/{chord,win32,darwin}.ts and ime/helper/hotkey-spec.ts.",
  parseCases,
  tables: {
    windowsVkCodes: WINDOWS_VK_CODES,
    windowsModifiers,
    macosKeyCodes: MACOS_KEY_CODES,
    macosMedia,
    linuxX11Keysyms: LINUX_X11_KEYSYMS,
  },
  unsupported: { macosCodes: macosUnsupportedCodes, windowsCodes: windowsUnsupportedCodes },
  platformSpecs: {
    windows: windowsSpecCases,
    linux: linuxSpecCases,
    darwin: darwinSpecCases,
    dispatch: dispatchCases,
  },
})

// ---------------------------------------------------------------- 7. catalog_and_assets
const assetsRaw = readFileSync(join(repoRoot, "runtime", "assets.json"), "utf8")
const assetsParsed = JSON.parse(assetsRaw) as { version: number; files: Record<string, { sha256: string; bytes: number; release?: string; parts?: unknown[] }> }
const manifest = loadManifest()
const assetEntries = Object.entries(assetsParsed.files).map(([name, record]) => ({
  name,
  sha256: record.sha256,
  bytes: record.bytes,
  release: record.release ?? null,
  parts: record.parts === undefined ? null : record.parts,
  partsCount: record.parts?.length ?? 0,
  validatedByAssetFor: assetFor(manifest, name),
}))
const archiveReferences = [
  ...MODELS.map((model) => ({ source: "catalog:" + model.id, archive: model.archive })),
  ...GPU_MODELS.map((spec) => ({ source: "gpu:" + spec.id, archive: spec.archive })),
  ...MIMO_MODELS.map((spec) => ({ source: "mimo:" + spec.id, archive: spec.archive })),
]
const missingArchives = archiveReferences.filter((item) => !(item.archive in assetsParsed.files))
const runnableGpuCases = [
  { availableBytes: 12000000000, capabilities: null },
  { availableBytes: 8000000000, capabilities: { integerDotProduct: false } },
  { availableBytes: 8000000000, capabilities: { integerDotProduct: true } },
  { availableBytes: 6000000000, capabilities: {} },
].map((item) => ({
  availableBytes: item.availableBytes,
  capabilities: item.capabilities,
  runnableIds: runnableGpuModels(item.availableBytes, item.capabilities ?? undefined).map((spec) => spec.id),
}))
const supportCases = GPU_MODELS.map((spec) => ({
  id: spec.id,
  quant: spec.quant,
  supportsDefault: supports(spec),
  supportsNoIdp: supports(spec, { integerDotProduct: false }),
  unsupportedReasonNoIdp: unsupportedReason(spec, { integerDotProduct: false }) ?? null,
}))
const contextCases = [30, 60, 120, 121, 300].map((seconds) => ({ seconds, context: contextFor(seconds) }))
const mimoRunnableCases = [10000000000, 8000000000, 7000000000].flatMap((availableBytes) => [
  { availableBytes, capabilities: null, runnableIds: runnableMimoModels(availableBytes, undefined).map((spec) => spec.id) },
  { availableBytes, capabilities: { integerDotProduct: false }, runnableIds: runnableMimoModels(availableBytes, { integerDotProduct: false }).map((spec) => spec.id) },
])
const xasrRunnableCases = [1000000000, 700000000, 500000000].flatMap((availableBytes) => [
  { availableBytes, capabilities: null, runnableIds: runnableXasrGpuModels(availableBytes, undefined).map((spec) => spec.id) },
  { availableBytes, capabilities: { integerDotProduct: false }, runnableIds: runnableXasrGpuModels(availableBytes, { integerDotProduct: false }).map((spec) => spec.id) },
])

writeFixture("catalog_and_assets.json", {
  description: "Golden provider catalog, GPU/MiMo/X-ASR specs and runtime/assets.json validation summary.",
  assets: {
    rawSha256: sha256Hex(assetsRaw),
    version: assetsParsed.version,
    fileCount: Object.keys(assetsParsed.files).length,
    totalBytes: Object.values(assetsParsed.files).reduce((sum, record) => sum + record.bytes, 0),
    files: assetEntries,
    archiveReferences,
    missingArchives,
  },
  catalog: {
    models: MODELS,
    defaultModelId: DEFAULT_MODEL_ID,
    modelIdsInPriorityOrder: modelIds(),
    modelsByPriority: modelsByPriority().map((model) => model.id),
  },
  gpu: {
    constants: { contextShort: CONTEXT_SHORT, contextLong: CONTEXT_LONG, shortRecordingSeconds: SHORT_RECORDING_SECONDS, cohereLanguages: COHERE_LANGUAGES },
    models: GPU_MODELS,
    contextCases,
    runnableCases: runnableGpuCases,
    supportCases,
  },
  mimo: {
    languages: MIMO_LANGUAGES,
    models: MIMO_MODELS,
    runnableCases: mimoRunnableCases,
    languageCases: ["auto", "zh", "en", "ja", ""].map((language) => ({ input: language, output: mimoLanguage(language) })),
  },
  xasr: {
    languages: XASR_LANGUAGES,
    models: XASR_MODELS,
    runnableCases: xasrRunnableCases,
    languageCases: ["auto", "zh", "en", "ja", ""].map((language) => ({ input: language, output: xasrLanguage(language) })),
  },
})

// ---------------------------------------------------------------- 8. manifest
writeFixture("manifest.json", {
  generatedAt: new Date().toISOString(),
  baseCommit: BASE_COMMIT,
  generator: "rust/scripts/export-golden-fixtures.ts",
  files: written,
})

console.log("exported " + (Object.keys(written).length - 1) + " golden fixtures + manifest into " + fixturesDir)
