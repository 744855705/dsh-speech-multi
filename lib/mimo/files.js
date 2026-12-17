/** Acquire the model files for one MiMo variant from its published release archive. */
import { existsSync } from 'node:fs';
import { mkdir, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { assetFor } from "../runtime/assets.js";
import { fetchArchive } from "../runtime/prepare.js";
import { extractTarZst } from "../runtime/tar.js";
import { mimoModelRoot } from "./spec.js";
import { acquirePrepareLock } from "../engine/prepare-lock.js";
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
export async function ensureMimoModels(input) {
    const root = mimoModelRoot(input.config);
    const main = join(root, input.spec.mainFile);
    const tokenizer = join(root, input.spec.tokenizerFile);
    if (existsSync(main) && existsSync(tokenizer))
        return { main, tokenizer };
    const lock = await acquirePrepareLock(input.config.dataRoot, `model-${input.spec.archive}`, {
        purpose: `download model ${input.spec.archive}`,
        fields: { archive: input.spec.archive, provider: input.spec.id },
        signal: input.signal,
        ...input.onNotice === undefined ? {} : {
            onWaiting: (owner) => {
                input.onNotice?.(`speech-multi is waiting for ${owner?.purpose ?? 'another MiMo model preparation'} (pid ${owner?.pid ?? 'unknown'})`);
            },
        },
    });
    try {
        if (existsSync(main) && existsSync(tokenizer))
            return { main, tokenizer };
        const record = assetFor(input.manifest, input.spec.archive);
        const cached = await fetchArchive({
            dataRoot: input.config.dataRoot,
            baseUrl: input.config.releaseBaseUrl,
            manifest: input.manifest,
            signal: input.signal,
            progressIntervalMs: input.config.progressIntervalMs,
            segments: input.config.downloadSegments,
            ...input.onProgress === undefined ? {} : { onProgress: input.onProgress },
        }, input.spec.archive, record);
        input.signal.throwIfAborted();
        await mkdir(root, { recursive: true });
        try {
            await extractTarZst(cached, root);
            if (!existsSync(main) || !existsSync(tokenizer)) {
                throw new Error(`speech-multi archive ${input.spec.archive} did not contain ${input.spec.mainFile} and ${input.spec.tokenizerFile}`);
            }
        }
        catch (error) {
            // The two files belong to this variant; the other variant sharing the directory must survive.
            await rm(main, { force: true });
            await rm(tokenizer, { force: true });
            throw error;
        }
        return { main, tokenizer };
    }
    finally {
        await lock.release();
    }
}
//# sourceMappingURL=files.js.map