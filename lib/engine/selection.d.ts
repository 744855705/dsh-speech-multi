/** A client that currently holds a provider. */
export interface SelectionEntry {
    readonly clientId: string;
    readonly role: 'plugin' | 'ime';
    readonly providerId: string;
    readonly pid: number;
    readonly host: string;
    readonly startedAt: number;
}
/** What a switch operation produced. */
export type SwitchSelectionResult = {
    readonly ok: true;
    readonly previousProviderId?: string | undefined;
} | {
    readonly ok: false;
    readonly error: string;
    readonly code: 'insufficient-vram';
    readonly neededBytes: number;
    readonly availableBytes: number;
    readonly previousProviderId?: string | undefined;
};
/** Inputs for one client's selection switch. */
export interface SwitchSelectionInput {
    readonly dataRoot: string;
    readonly clientId: string;
    readonly role: 'plugin' | 'ime';
    readonly providerId: string;
    /** GPU footprint and usable capacity for the new provider; absent for CPU providers. */
    readonly gpu?: {
        readonly requiredBytes: number;
        readonly capacityBytes: number;
    } | undefined;
    /** Best-effort unload of a provider backend that nobody holds any more. */
    readonly unload?: ((providerId: string) => Promise<void>) | undefined;
}
export declare function selectionFilePath(dataRoot: string): string;
/**
 * Every live client selection.
 * @param dataRoot - shared data directory.
 * @returns active selection entries.
 */
export declare function readSelections(dataRoot: string): Promise<SelectionEntry[]>;
/**
 * Clients currently holding one provider.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @returns live holders.
 */
export declare function selectionHolders(dataRoot: string, providerId: string): Promise<SelectionEntry[]>;
/**
 * Record a client's selection and return its previous one.
 * @param dataRoot - shared data directory.
 * @param clientId - stable id for this client instance.
 * @param role - plugin or IME.
 * @param providerId - newly selected provider.
 * @returns the previous selection, if any.
 */
export declare function setSelection(dataRoot: string, clientId: string, role: 'plugin' | 'ime', providerId: string): Promise<SelectionEntry | undefined>;
/**
 * Release a client's selection.
 * @param dataRoot - shared data directory.
 * @param clientId - client instance id.
 * @returns the selection that was removed.
 */
export declare function releaseSelection(dataRoot: string, clientId: string): Promise<SelectionEntry | undefined>;
/**
 * Switch one client to a provider, releasing its old hold and pre-checking the new provider.
 * @param input - client, target provider and optional GPU footprint.
 * @returns whether the provider is usable or must be marked unavailable.
 */
export declare function switchSelection(input: SwitchSelectionInput): Promise<SwitchSelectionResult>;
/**
 * Release a client's hold and unload the provider when nobody else holds it.
 * @param dataRoot - shared data directory.
 * @param clientId - client instance id.
 * @param unload - best-effort backend unload.
 */
export declare function releaseClientSelection(dataRoot: string, clientId: string, unload?: ((providerId: string) => Promise<void>) | undefined): Promise<void>;
/** Human-readable summary used in diagnostics and tests. */
export declare function describeSelectionError(error: unknown): string;
