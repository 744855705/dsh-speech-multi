import type { Config } from '../config.ts';
import { type AssetManifest } from '../runtime/assets.ts';
import type { DownloadProgress } from '../runtime/download.ts';
import { type MimoModelSpec } from './spec.ts';
/** Inputs for making one MiMo model pair available. */
export interface MimoModelInstallInput {
    readonly config: Config;
    readonly spec: MimoModelSpec;
    readonly manifest: AssetManifest;
    readonly signal: AbortSignal;
    readonly onProgress?: ((progress: DownloadProgress) => void) | undefined;
    /** Notice while another process is preparing the same archive. */
    readonly onNotice?: ((message: string) => void) | undefined;
}
/** What one installed variant provides. */
export interface MimoModelFiles {
    readonly main: string;
    readonly tokenizer: string;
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
export declare function ensureMimoModels(input: MimoModelInstallInput): Promise<MimoModelFiles>;
