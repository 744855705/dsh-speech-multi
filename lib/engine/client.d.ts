import { type EngineClientRole, type EngineEvent, type StatusResult, type TranscribeResult } from './protocol.ts';
/** Error raised by a backend or by the client's transport. */
export declare class EngineClientError extends Error {
    readonly code?: string | undefined;
    constructor(message: string, code?: string | undefined);
}
/** Options for one provider client. */
export interface EngineClientOptions {
    readonly dataRoot: string;
    readonly providerId: string;
    readonly role?: EngineClientRole | undefined;
    readonly clientId?: string | undefined;
    /** Engine binary override; defaults to the bundled native binary. */
    readonly binaryPath?: string | undefined;
    /** Extra environment for the spawned backend. */
    readonly env?: Readonly<Record<string, string | undefined>> | undefined;
    /** How long to wait for a backend to accept connections. */
    readonly startTimeoutMs?: number | undefined;
    readonly platform?: NodeJS.Platform | undefined;
}
/** One client connection to a provider backend. */
export declare class EngineClient {
    private readonly options;
    private readonly endpoint;
    private connection;
    private connecting;
    private closed;
    private nextId;
    private readonly listeners;
    private lastEvent;
    private readonly binary;
    private readonly env;
    private readonly role;
    private readonly clientId;
    constructor(options: EngineClientOptions);
    /** Provider id this client talks to. */
    get providerId(): string;
    /** Register a state event listener. A recent event is replayed immediately. */
    onEvent(listener: (event: EngineEvent) => void): () => void;
    /**
     * Ensure a live, authenticated connection, starting a backend if necessary.
     * @returns after the hello and subscription handshake succeeded.
     */
    connect(): Promise<void>;
    private open;
    private connectExisting;
    private establish;
    private drop;
    private requestOn;
    private request;
    status(): Promise<StatusResult>;
    prepare(): Promise<void>;
    cancel(): Promise<void>;
    transcribe(input: {
        readonly audio: Uint8Array;
        readonly language: string;
        readonly hotwords?: readonly string[] | undefined;
    }, signal?: AbortSignal): Promise<TranscribeResult>;
    /**
     * Ask an already-running backend to release its resident model via a short connection.
     * Never starts a backend: an absent one has nothing to unload.
     */
    unloadExisting(): Promise<boolean>;
    /**
     * Drop the active socket without permanently closing this client.
     * Allows an unused provider backend to observe zero connected clients and idle-exit, while
     * keeping this client able to reconnect automatically if the user selects it again later.
     */
    disconnect(): void;
    /** Ask the backend to shut down; used by tests and maintenance, not by normal client unload. */
    shutdown(): Promise<void>;
    /** Close the local connection only; the backend keeps serving other clients. */
    close(): void;
}
