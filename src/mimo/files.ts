/** Acquire the model files for one MiMo variant from its published release archive. */
import { existsSync } from 'node:fs'
import { mkdir, rm } from 'node:fs/promises'
import { join } from 'node:path'
import type { Config } from '../config.ts'
import { assetFor, type AssetManifest } from '../runtime/assets.ts'
import type { DownloadProgress } from '../runtime/download.ts'
import { fetchArchive } from '../runtime/prepare.ts'
import { extractTarZst } from '../runtime/tar.ts'
import { mimoModelRoot, type MimoModelSpec } from './spec.ts'
import { acquirePrepareLock } from '../engine/prepare-lock.ts'

/** Inputs for making one MiMo model pair available. */
export interface MimoModelInstallInput {
  readonly config: Config
  readonly spec: MimoModelSpec
  readonly manifest: AssetManifest
  readonly signal: AbortSignal
  readonly onProgress?: ((progress: DownloadProgress) => void) | undefined
  /** Notice while another process is preparing the same archive. */
  readonly onNotice?: ((message: string) => void) | undefined
}

/** What one installed variant provides. */
export interface MimoModelFiles {
  readonly main: string
  readonly tokenizer: string
}

/**
 * Make the main and tokenizer GGUF files for one variant available.
 *
 * Local files win, matching the GPU providers: a pair already placed under `mimoLocalRoot` is used
 * without touching the network. Otherwise the variant's archive is downloaded, verified and
 * extracted beside any other variant already sharing the directory.
 * @param input - configuration, variant, manifest and cancellation.
 * @returns the two paths the CrispASR server needs.
 * @throws when the archive is not published, the download fails, or extraction leaves a file out.
 */
export async function ensureMimoModels(input: MimoModelInstallInput): Promise<MimoModelFiles> {
  const root = mimoModelRoot(input.config)
  const main = join(root, input.spec.mainFile)
  const tokenizer = join(root, input.spec.tokenizerFile)
  if (existsSync(main) && existsSync(tokenizer)) return { main, tokenizer }
  const lock = await acquirePrepareLock(input.config.dataRoot, `model-${input.spec.archive}`, {
    purpose: `download model ${input.spec.archive}`,
    fields: { archive: input.spec.archive, provider: input.spec.id },
    signal: input.signal,
    ...input.onNotice === undefined ? {} : {
      onWaiting: (owner) => {
        input.onNotice?.(`speech-multi is waiting for ${owner?.purpose ?? 'another MiMo model preparation'} (pid ${owner?.pid ?? 'unknown'})`)
      },
    },
  })
  try {
    if (existsSync(main) && existsSync(tokenizer)) return { main, tokenizer }
    const record = assetFor(input.manifest, input.spec.archive)
    const cached = await fetchArchive({
      dataRoot: input.config.dataRoot,
      baseUrl: input.config.releaseBaseUrl,
      manifest: input.manifest,
      signal: input.signal,
      progressIntervalMs: input.config.progressIntervalMs,
      segments: input.config.downloadSegments,
      ...input.onProgress === undefined ? {} : { onProgress: input.onProgress },
    }, input.spec.archive, record)
    input.signal.throwIfAborted()
    await mkdir(root, { recursive: true })
    try {
      await extractTarZst(cached, root)
      if (!existsSync(main) || !existsSync(tokenizer)) {
        throw new Error(`speech-multi archive ${input.spec.archive} did not contain ${input.spec.mainFile} and ${input.spec.tokenizerFile}`)
      }
    } catch (error) {
      // The two files belong to this variant; the other variant sharing the directory must survive.
      await rm(main, { force: true })
      await rm(tokenizer, { force: true })
      throw error
    }
    return { main, tokenizer }
  } finally {
    await lock.release()
  }
}
