/** Protocol revision; a client refuses a backend that speaks another one. */
export declare const ENGINE_PROTOCOL_VERSION = 1;
/** Client role reported in the handshake. */
export type EngineClientRole = 'plugin' | 'ime' | 'test';
/** Derive the socket address and lock/token paths for one provider backend. */
export interface EngineEndpoint {
    readonly dataRoot: string;
    readonly providerId: string;
    readonly hash: string;
    readonly runDirectory: string;
    readonly address: string;
    readonly lockPath: string;
    readonly logPath: string;
}
/**
 * Resolve the stable endpoint of one (dataRoot, providerId) backend.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @param platform - host platform.
 * @returns socket/pipe address and metadata paths.
 */
export declare function engineEndpoint(dataRoot: string, providerId: string, platform?: NodeJS.Platform): EngineEndpoint;
/** A request before the client assigns its id. */
export type EngineRequestPayload = {
    readonly type: 'status';
} | {
    readonly type: 'prepare';
} | {
    readonly type: 'cancel';
} | {
    readonly type: 'unload';
} | {
    readonly type: 'subscribe';
} | {
    readonly type: 'shutdown';
} | {
    readonly type: 'transcribe';
    readonly audio: string;
    readonly language: string;
    readonly hotwords?: readonly string[] | undefined;
};
/** A request after id assignment. */
export type EngineRequest = {
    readonly type: 'hello';
    readonly id: number;
    readonly token: string;
    readonly protocol: number;
    readonly clientId?: string | undefined;
    readonly role?: EngineClientRole | undefined;
} | (EngineRequestPayload & {
    readonly id: number;
});
/** Successful or failed response to one request. */
export type EngineResponse = {
    readonly type: 'response';
    readonly id: number;
    readonly ok: true;
    readonly result?: unknown;
} | {
    readonly type: 'response';
    readonly id: number;
    readonly ok: false;
    readonly error: {
        readonly message: string;
        readonly code?: string | undefined;
    };
};
/** Server-pushed event. */
export type EngineEvent = {
    readonly type: 'event';
    readonly event: 'state';
    readonly data: unknown;
};
/** Handshake result. */
export interface HelloResult {
    readonly protocol: number;
    readonly providerId: string;
    readonly engineVersion: string;
    readonly capabilities: readonly string[];
}
/** Result of a transcription request. */
export interface TranscribeResult {
    readonly text: string;
    readonly audioSeconds: number;
    readonly inferenceSeconds: number;
}
/** Result of a status request. */
export interface StatusResult {
    readonly providerId: string;
    readonly preparation: unknown;
    readonly busy: boolean;
    readonly preparing: boolean;
}
/** Encode one line-delimited message. */
export declare function encodeMessage(message: unknown): string;
/**
 * Extract complete newline-delimited messages from a growing buffer.
 * @param buffer - accumulated text.
 * @returns parsed messages and the unconsumed remainder.
 */
export declare function decodeMessages<T>(buffer: string): {
    readonly messages: T[];
    readonly rest: string;
};
