/**
 * Keep one client's selection hold and GPU pre-check in step with the provider chosen by its UI.
 *
 * DeepSeek Harness owns the plugin selection and exposes changes through its official `follow()`
 * stream; the plugin does not wrap `configure()` to make this work. The IME calls the same engine
 * selection logic when its own setting changes.
 */
import type { Context } from '@deepseek-ai/cordis';
import type { Config } from '../config.ts';
import type { VisibleProviders } from '../engine/catalog.ts';
import type { EngineSpeechProvider } from './engine-provider.ts';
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
    private unloadProvider;
    /** Re-run the VRAM pre-check for the currently selected provider (e.g. after another client freed GPU memory). */
    recheck(providerId: string): Promise<void>;
    private follow;
    private apply;
    /** Stop observing and release this plugin's hold; other clients keep their providers. */
    dispose(): Promise<void>;
}
