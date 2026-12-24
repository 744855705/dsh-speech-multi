/**
 * One provider backend process.
 *
 * The backend owns exactly one provider: it loads the shared configuration, creates the provider
 * implementation, serves its preparation state and transcription over a local socket, and exits
 * after its clients are gone and its idle period has elapsed. The single-instance lock is the
 * provider's run lock, so plugin and IME always meet the same backend.
 */
import { createServer } from 'node:net';
import { chmod, mkdir, stat, unlink } from 'node:fs/promises';
import { dirname } from 'node:path';
import { timingSafeEqual } from 'node:crypto';
import { loadManifest } from "../runtime/assets.js";
import { withSuppliedRuntime } from "../gpu/host.js";
import { cleanupOrphansForProvider } from "../gpu/ledger.js";
import { releaseAll } from "../gpu/registry.js";
import { acquireFileLock, LockHeldError } from "./file-lock.js";
import { releaseVram } from "./gpu-ledger.js";
import { selectionHolders } from "./selection.js";
import { resolveBackendProvider } from "./catalog.js";
import { readSharedConfig, sharedConfigPath, sharedToConfig } from "./shared-config.js";
import { createProviderInstance } from "./provider-factory.js";
import { BackendLogger } from "./backend-log.js";
import { standaloneContext } from "./standalone-subprocess.js";
import { decodeMessages, encodeMessage, engineEndpoint, ENGINE_PROTOCOL_VERSION, } from "./protocol.js";
function preparingPhase(phase) {
    return phase === 'checking' || phase === 'downloading' || phase === 'loading' || phase === 'waking' || phase === 'cancelling';
}
function preparationPhase(state) {
    return typeof state === 'object' && state !== null ? state.phase : undefined;
}
function response(id, result) {
    return result === undefined
        ? { type: 'response', id, ok: true }
        : { type: 'response', id, ok: true, result };
}
function failure(id, message, code) {
    return { type: 'response', id, ok: false, error: { message, ...code === undefined ? {} : { code } } };
}
function errorCode(error) {
    if (typeof error === 'object' && error !== null && typeof error.code === 'string') {
        return error.code;
    }
    return undefined;
}
function errorMessage(error) {
    return error instanceof Error ? error.message : String(error);
}
const HOT_RELOAD_KEYS = [
    'releaseBaseUrl',
    'threads',
    'vadThreshold',
    'minSilenceSeconds',
    'minSpeechSeconds',
    'maxSpeechSeconds',
    'maxRecordingSeconds',
    'maxAudioBytes',
    'prepareTimeoutMs',
    'inferenceTimeoutMs',
    'idleTimeoutMs',
    'maxPending',
    'graceMs',
    'maxLogBytes',
    'maxResponseBytes',
    'progressIntervalMs',
    'downloadSegments',
    'buildJobs',
    'keepAliveSeconds',
];
function applyHotConfig(target, next) {
    const mutable = target;
    const source = next;
    for (const key of HOT_RELOAD_KEYS)
        mutable[key] = source[key];
}
function validId(value) {
    return typeof value === 'number' && Number.isInteger(value) && value >= 0;
}
function parseRequest(message) {
    if (typeof message !== 'object' || message === null)
        return undefined;
    const record = message;
    if (typeof record.type !== 'string' || !validId(record.id))
        return undefined;
    switch (record.type) {
        case 'hello':
            return typeof record.token === 'string' && typeof record.protocol === 'number'
                ? record
                : undefined;
        case 'status':
        case 'prepare':
        case 'cancel':
        case 'unload':
        case 'subscribe':
        case 'shutdown':
            return record;
        case 'transcribe':
            return typeof record.audio === 'string' && typeof record.language === 'string'
                ? record
                : undefined;
        default:
            return undefined;
    }
}
/**
 * Start the backend for one provider.
 *
 * Returns undefined when another live backend already owns the provider; the caller should then
 * simply exit and let clients connect to the winner.
 * @param options - data root, provider id and optional platform/close hook.
 * @returns the running backend, or undefined when a live instance already owns the lock.
 */
export async function startBackend(options) {
    const platform = options.platform ?? process.platform;
    const endpoint = engineEndpoint(options.dataRoot, options.providerId, platform);
    await mkdir(endpoint.runDirectory, { recursive: true });
    let lock;
    try {
        lock = await acquireFileLock(endpoint.lockPath, {
            purpose: `speech-engine:${options.providerId}`,
            fields: { providerId: options.providerId, dataRoot: options.dataRoot, address: endpoint.address },
            waitMs: 0,
            stale: 'clear',
        });
    }
    catch (error) {
        if (error instanceof LockHeldError)
            return undefined;
        throw error;
    }
    const logger = new BackendLogger(endpoint.logPath, 256 * 1024);
    let config;
    let lastConfigMtimeMs = 0;
    let server;
    let provider;
    let unsubscribe;
    let idleTimer;
    let idleSince = Date.now();
    let closing = false;
    const connections = new Set();
    const serverAbort = new AbortController();
    let activeRequests = 0;
    const token = lock.owner.token;
    const refreshSharedConfig = async () => {
        if (closing || config === undefined)
            return;
        const path = sharedConfigPath(options.dataRoot);
        const info = await stat(path).catch(() => undefined);
        const mtime = info?.mtimeMs ?? 0;
        if (mtime === lastConfigMtimeMs)
            return;
        try {
            const shared = await readSharedConfig(options.dataRoot);
            const next = withSuppliedRuntime(sharedToConfig(shared));
            applyHotConfig(config, next);
            lastConfigMtimeMs = mtime;
            logger.info('reloaded shared configuration');
        }
        catch (error) {
            logger.warn(`could not reload shared configuration: ${errorMessage(error)}`);
        }
    };
    const broadcast = (state) => {
        const event = { type: 'event', event: 'state', data: state };
        const line = encodeMessage(event);
        for (const connection of connections) {
            if (connection.authenticated && connection.subscribed && !connection.closed) {
                connection.socket.write(line);
            }
        }
    };
    const close = async (notify = true) => {
        if (closing)
            return;
        closing = true;
        if (idleTimer !== undefined)
            clearTimeout(idleTimer);
        idleTimer = undefined;
        serverAbort.abort(new Error('speech-multi backend closing'));
        for (const connection of connections) {
            connection.closed = true;
            connection.abort.abort(new Error('speech-multi backend closing'));
            connection.socket.destroy();
        }
        connections.clear();
        if (server !== undefined) {
            await new Promise((resolve) => {
                server?.close(() => resolve());
            });
        }
        unsubscribe?.();
        unsubscribe = undefined;
        if (provider !== undefined) {
            await provider.cancel().catch(() => undefined);
            await provider.dispose?.().catch(() => undefined);
        }
        if (config !== undefined) {
            await releaseAll(config.dataRoot).catch(() => undefined);
            await releaseVram(config.dataRoot, options.providerId).catch(() => undefined);
        }
        if (platform !== 'win32')
            await unlink(endpoint.address).catch(() => undefined);
        await logger.flush();
        await lock.release();
        logger.info('backend closed');
        await logger.flush();
        if (notify)
            options.onClosed?.();
    };
    const scheduleIdle = () => {
        if (closing || config === undefined)
            return;
        if (idleTimer !== undefined)
            clearTimeout(idleTimer);
        if (config.idleTimeoutMs <= 0)
            return;
        const idleTimeoutMs = config.idleTimeoutMs;
        if (activeRequests > 0 || connections.size > 0 || preparingPhase(preparationPhase(provider?.snapshot()))) {
            idleSince = Date.now();
        }
        const delay = Math.min(idleTimeoutMs, 60_000);
        idleTimer = setTimeout(() => {
            idleTimer = undefined;
            if (closing)
                return;
            void refreshSharedConfig().finally(() => {
                if (closing || config === undefined)
                    return;
                if (activeRequests > 0 || connections.size > 0 || preparingPhase(preparationPhase(provider?.snapshot()))) {
                    scheduleIdle();
                    return;
                }
                const effectiveIdleTimeoutMs = config.idleTimeoutMs;
                if (effectiveIdleTimeoutMs <= 0)
                    return;
                const remaining = idleSince + effectiveIdleTimeoutMs - Date.now();
                if (remaining > 0) {
                    idleTimer = setTimeout(() => {
                        idleTimer = undefined;
                        scheduleIdle();
                    }, Math.min(remaining, 60_000));
                    idleTimer.unref?.();
                    return;
                }
                void close();
            });
        }, delay);
        idleTimer.unref?.();
    };
    const handleRequest = async (connection, request) => {
        const send = (message) => {
            if (!connection.closed)
                connection.socket.write(encodeMessage(message));
        };
        if (request.type === 'hello') {
            if (connection.authenticated) {
                send(failure(request.id, 'already authenticated', 'protocol-error'));
                return;
            }
            if (request.protocol !== ENGINE_PROTOCOL_VERSION) {
                send(failure(request.id, `speech engine protocol ${request.protocol} does not match backend protocol ${ENGINE_PROTOCOL_VERSION}`, 'protocol-mismatch'));
                connection.closed = true;
                connection.socket.end();
                return;
            }
            const gave = Buffer.from(request.token);
            const expected = Buffer.from(token);
            if (gave.length !== expected.length || !timingSafeEqual(gave, expected)) {
                send(failure(request.id, 'speech engine authentication failed', 'unauthorized'));
                connection.closed = true;
                connection.socket.end();
                return;
            }
            connection.authenticated = true;
            const result = {
                protocol: ENGINE_PROTOCOL_VERSION,
                providerId: options.providerId,
                engineVersion: process.env.npm_package_version ?? 'unknown',
                capabilities: ['prepare', 'cancel', 'transcribe', 'status', 'unload'],
            };
            send(response(request.id, result));
            return;
        }
        if (!connection.authenticated) {
            send(failure(request.id, 'speech engine request before authentication', 'unauthorized'));
            return;
        }
        if (provider === undefined || config === undefined) {
            send(failure(request.id, 'speech engine provider is not initialized', 'internal-error'));
            return;
        }
        switch (request.type) {
            case 'status': {
                await refreshSharedConfig();
                const result = {
                    providerId: options.providerId,
                    preparation: provider.snapshot(),
                    busy: activeRequests > 0,
                    preparing: preparingPhase(preparationPhase(provider.snapshot())),
                };
                send(response(request.id, result));
                return;
            }
            case 'subscribe': {
                connection.subscribed = true;
                send(response(request.id));
                send({ type: 'event', event: 'state', data: provider.snapshot() });
                return;
            }
            case 'prepare': {
                await refreshSharedConfig();
                try {
                    provider.prepare({});
                }
                catch (error) {
                    send(failure(request.id, errorMessage(error)));
                    return;
                }
                send(response(request.id));
                scheduleIdle();
                return;
            }
            case 'cancel': {
                try {
                    await provider.cancel();
                }
                catch (error) {
                    send(failure(request.id, errorMessage(error)));
                    return;
                }
                send(response(request.id));
                scheduleIdle();
                return;
            }
            case 'unload': {
                if (activeRequests > 0 || preparingPhase(preparationPhase(provider.snapshot()))) {
                    send(failure(request.id, 'speech-multi backend is busy', 'busy'));
                    return;
                }
                // Another client may have selected this provider after the caller checked holders and
                // before this request arrived. Refuse to unload a held provider; the caller's unload is
                // best-effort and its own selection remains valid.
                const holders = await selectionHolders(config.dataRoot, options.providerId).catch(() => []);
                if (holders.length > 0) {
                    send(failure(request.id, 'speech-multi provider is held by a client', 'held'));
                    return;
                }
                await provider.unload?.().catch(() => undefined);
                await releaseAll(config.dataRoot).catch(() => undefined);
                await releaseVram(config.dataRoot, options.providerId).catch(() => undefined);
                send(response(request.id));
                scheduleIdle();
                return;
            }
            case 'shutdown': {
                send(response(request.id));
                setTimeout(() => {
                    void close();
                }, 0);
                return;
            }
            case 'transcribe': {
                await refreshSharedConfig();
                let audio;
                try {
                    audio = Buffer.from(request.audio, 'base64');
                }
                catch {
                    send(failure(request.id, 'speech-multi audio payload is not valid base64', 'invalid-input'));
                    return;
                }
                if (audio.length === 0) {
                    send(failure(request.id, 'speech-multi audio payload is empty', 'invalid-input'));
                    return;
                }
                if (request.hotwords !== undefined && (!Array.isArray(request.hotwords) || request.hotwords.some((term) => typeof term !== 'string'))) {
                    send(failure(request.id, 'speech-multi hotwords must be an array of strings', 'invalid-input'));
                    return;
                }
                activeRequests += 1;
                if (idleTimer !== undefined) {
                    clearTimeout(idleTimer);
                    idleTimer = undefined;
                }
                const signal = AbortSignal.any([connection.abort.signal, serverAbort.signal]);
                try {
                    const result = await provider.transcribe({ audio, language: request.language }, signal, request.hotwords === undefined ? undefined : { hotwords: request.hotwords });
                    const reply = {
                        text: result.text,
                        audioSeconds: result.audioSeconds,
                        inferenceSeconds: result.inferenceSeconds,
                    };
                    send(response(request.id, reply));
                }
                catch (error) {
                    send(failure(request.id, errorMessage(error), errorCode(error)));
                }
                finally {
                    activeRequests -= 1;
                    scheduleIdle();
                }
                return;
            }
        }
    };
    const handleConnection = (socket) => {
        const connection = {
            socket,
            buffer: '',
            authenticated: false,
            subscribed: false,
            abort: new AbortController(),
            closed: false,
        };
        connections.add(connection);
        socket.setEncoding('utf8');
        socket.on('data', (chunk) => {
            if (connection.closed)
                return;
            connection.buffer += chunk;
            let decoded;
            try {
                decoded = decodeMessages(connection.buffer);
            }
            catch {
                connection.closed = true;
                socket.destroy();
                return;
            }
            connection.buffer = decoded.rest;
            for (const message of decoded.messages) {
                const request = parseRequest(message);
                if (request === undefined) {
                    connection.socket.write(encodeMessage({ type: 'response', id: 0, ok: false, error: { message: 'speech engine received a malformed request', code: 'protocol-error' } }));
                    continue;
                }
                void handleRequest(connection, request).catch((error) => {
                    connection.socket.write(encodeMessage(failure(request.id, errorMessage(error))));
                });
            }
        });
        const cleanup = () => {
            if (connection.closed) {
                connection.subscribed = false;
            }
            else {
                connection.closed = true;
            }
            connections.delete(connection);
            connection.abort.abort(new Error('speech-multi client disconnected'));
            if (activeRequests === 0 && connections.size === 0)
                idleSince = Date.now();
            scheduleIdle();
        };
        socket.on('close', cleanup);
        socket.on('error', cleanup);
    };
    try {
        const shared = await readSharedConfig(options.dataRoot);
        const initialStat = await stat(sharedConfigPath(options.dataRoot)).catch(() => undefined);
        lastConfigMtimeMs = initialStat?.mtimeMs ?? 0;
        config = withSuppliedRuntime(sharedToConfig(shared));
        logger.info(`starting backend for ${options.providerId}`);
        const resolution = resolveBackendProvider(config, options.providerId, { logger, platform });
        if (resolution === undefined)
            throw new Error(`speech-multi provider ${options.providerId} is not visible on this host`);
        const resolved = resolution.provider;
        const visible = resolution.visible;
        if (resolved.descriptor.kind === 'gpu' || resolved.descriptor.device === 'gpu') {
            const stopped = await cleanupOrphansForProvider(options.dataRoot, options.providerId).catch(() => []);
            if (stopped.length > 0)
                logger.warn(`stopped ${stopped.length} leftover runtime process(es) for ${options.providerId}`);
        }
        const manifest = loadManifest();
        const context = standaloneContext(logger);
        provider = createProviderInstance(resolved.descriptor, config, context, manifest, visible, resolved);
        unsubscribe = provider.subscribe(() => {
            broadcast(provider?.snapshot());
            scheduleIdle();
        });
        provider.inspect?.();
        if (platform !== 'win32') {
            await mkdir(dirname(endpoint.address), { recursive: true, mode: 0o700 });
            await unlink(endpoint.address).catch(() => undefined);
        }
        server = createServer(handleConnection);
        await new Promise((resolve, reject) => {
            server?.once('error', reject);
            server?.listen(endpoint.address, () => {
                server?.off('error', reject);
                resolve();
            });
        });
        if (platform !== 'win32')
            await chmod(endpoint.address, 0o600).catch(() => undefined);
        server.on('error', (error) => {
            logger.warn('backend server error', error);
        });
        logger.info(`backend listening on ${endpoint.address}`);
        scheduleIdle();
        return {
            providerId: options.providerId,
            lockPath: endpoint.lockPath,
            address: endpoint.address,
            close,
        };
    }
    catch (error) {
        logger.warn(`backend failed to start: ${errorMessage(error)}`);
        await logger.flush();
        await close(false).catch(() => undefined);
        throw error;
    }
}
//# sourceMappingURL=backend.js.map