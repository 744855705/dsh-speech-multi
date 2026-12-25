import type { Context } from '@deepseek-ai/cordis';
import type { Config } from '../config.ts';
import type { EngineSpeechProvider, VisibleProviders } from './engine-provider.ts';
/** Keeps the plugin's selected provider held and pre-checked. */
export declare class SelectionSync {
    private readonly ctx;
    private readonly config;
    private readonly visible;
    private readonly providers;
    private readonly clientId;
    private readonly abort;
    private task;
    private current;
    private disposed;
    constructor(ctx: Context, config: Config, visible: VisibleProviders, providers: ReadonlyMap<string, EngineSpeechProvider>, clientId: string);
    /** Start observing the host's selection. */
    start(): void;
    private select;
    private release;
    private markUnavailable;
    /** Re-run the selection and VRAM pre-check for the currently selected provider. */
    recheck(providerId: string): Promise<void>;
    private follow;
    private apply;
    /** Stop observing and release this plugin's hold; other clients keep their providers. */
    dispose(): Promise<void>;
}
