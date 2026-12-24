/**
 * Client for one provider backend.
 *
 * The client never starts a worker or a model server itself. It connects to the provider's local
 * socket, starting the backend only when no live instance owns the run lock, and speaks the small
 * JSON protocol. Closing a client never stops the backend: another plugin, the IME or an idle
 * period decides when the provider may release its resources.
 */
import { spawn } from 'node:child_process';
import { connect as connectSocket } from 'node:net';
import { mkdir } from 'node:fs/promises';
import { dirname } from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { lockOwnerAlive, readLockFile } from "./file-lock.js";
import { logTail } from "./backend-log.js";
import { decodeMessages, encodeMessage, engineEndpoint, ENGINE_PROTOCOL_VERSION, } from "./protocol.js";
/** Error raised by a backend or by the client's transport. */
export class EngineClientError extends Error {
    code;
    constructor(message, code) {
        super(message);
        this.code = code;
        this.name = 'EngineClientError';
    }
}
function sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
}
function backendEntry() {
    const fromSource = import.meta.url.endsWith('.ts');
    const url = new URL(fromSource ? './backend-entry.ts' : './backend-entry.js', import.meta.url);
    return {
        path: fileURLToPath(url),
        argv: fromSource ? ['--import', createRequire(import.meta.url).resolve('tsx/esm')] : [],
    };
}
function errorMessage(error) {
    return error instanceof Error ? error.message : String(error);
}
/** One client connection to a provider backend. */
export class EngineClient {
    options;
    endpoint;
    connection;
    connecting;
    closed = false;
    nextId = 1;
    listeners = new Set();
    lastEvent;
    nodePath;
    entry;
    role;
    clientId;
    constructor(options) {
        this.options = options;
        this.endpoint = engineEndpoint(options.dataRoot, options.providerId, options.platform);
        this.nodePath = options.nodePath ?? process.execPath;
        this.entry = options.entryPath === undefined
            ? backendEntry()
            : {
                path: options.entryPath,
                argv: options.entryPath.endsWith('.ts')
                    ? ['--import', createRequire(import.meta.url).resolve('tsx/esm')]
                    : [],
            };
        this.role = options.role ?? 'plugin';
        this.clientId = options.clientId ?? `${this.role}:${process.pid}:${Math.random().toString(36).slice(2, 10)}`;
    }
    /** Provider id this client talks to. */
    get providerId() {
        return this.options.providerId;
    }
    /** Register a state event listener. A recent event is replayed immediately. */
    onEvent(listener) {
        this.listeners.add(listener);
        if (this.lastEvent !== undefined)
            listener(this.lastEvent);
        return () => {
            this.listeners.delete(listener);
        };
    }
    /**
     * Ensure a live, authenticated connection, starting a backend if necessary.
     * @returns after the hello and subscription handshake succeeded.
     */
    async connect() {
        if (this.closed)
            throw new EngineClientError('speech-multi client is closed');
        if (this.connection !== undefined && !this.connection.closed && this.connection.authenticated)
            return;
        if (this.connecting !== undefined) {
            await this.connecting;
            if (this.closed)
                throw new EngineClientError('speech-multi client is closed');
            if (this.connection === undefined || this.connection.closed || !this.connection.authenticated) {
                throw new EngineClientError('speech-multi backend connection is unavailable');
            }
            return;
        }
        this.connecting = this.open().finally(() => {
            this.connecting = undefined;
        });
        await this.connecting;
        if (this.closed)
            throw new EngineClientError('speech-multi client is closed');
    }
    async open() {
        await mkdir(this.endpoint.runDirectory, { recursive: true });
        if (await this.connectExisting())
            return;
        if (this.closed)
            throw new EngineClientError('speech-multi client is closed');
        let spawnFailed = false;
        let lastSpawn = Date.now();
        let child = this.spawnBackend(() => {
            spawnFailed = true;
        });
        const timeout = this.options.startTimeoutMs ?? 20_000;
        const deadline = Date.now() + timeout;
        for (;;) {
            if (this.closed)
                throw new EngineClientError('speech-multi client is closed');
            if (await this.connectExisting())
                return;
            if (this.closed)
                throw new EngineClientError('speech-multi client is closed');
            // A backend that was already closing when we spawned can exit with LockHeldError while
            // still owning the run lock. Once it disappears, start a fresh one instead of waiting out
            // the whole timeout against a dead socket.
            const read = await readLockFile(this.endpoint.lockPath);
            const liveOwner = read.owner !== undefined && lockOwnerAlive(read.owner);
            const exited = child.exitCode !== null || child.signalCode !== null || spawnFailed;
            if (!liveOwner && exited && Date.now() - lastSpawn >= 250) {
                spawnFailed = false;
                lastSpawn = Date.now();
                child = this.spawnBackend(() => {
                    spawnFailed = true;
                });
            }
            if (Date.now() >= deadline) {
                const tail = await logTail(this.endpoint.logPath);
                throw new EngineClientError(`speech-multi could not start backend for ${this.options.providerId}: ${tail.trim().split('\n').slice(-4).join(' | ') || 'no readiness output'}`);
            }
            await sleep(50);
        }
    }
    async connectExisting() {
        if (this.closed)
            return false;
        const read = await readLockFile(this.endpoint.lockPath);
        if (read.owner === undefined || !lockOwnerAlive(read.owner))
            return false;
        let socket;
        try {
            socket = await new Promise((resolve, reject) => {
                const candidate = connectSocket(this.endpoint.address);
                const timer = setTimeout(() => {
                    candidate.destroy();
                    reject(new Error('connect timeout'));
                }, 1_500);
                candidate.once('connect', () => {
                    clearTimeout(timer);
                    resolve(candidate);
                });
                candidate.once('error', (error) => {
                    clearTimeout(timer);
                    reject(error);
                });
            });
        }
        catch {
            return false;
        }
        try {
            await this.establish(socket, read.owner.token);
            if (this.closed) {
                socket.destroy();
                return false;
            }
            return true;
        }
        catch (error) {
            socket.destroy();
            // A protocol or authentication mismatch is a real failure, not a missing backend.
            if (error instanceof EngineClientError && (error.code === 'protocol-mismatch' || error.code === 'unauthorized'))
                throw error;
            return false;
        }
    }
    spawnBackend(onError) {
        const argv = [
            this.nodePath,
            ...this.entry.argv,
            this.entry.path,
            this.options.providerId,
            this.options.dataRoot,
        ];
        const child = spawn(argv[0] ?? this.nodePath, argv.slice(1), {
            // Source runs need the loader resolvable from the working directory; the built layout has
            // its dependencies beside the entry instead.
            cwd: dirname(this.entry.path),
            env: { ...process.env, ...this.options.env },
            stdio: 'ignore',
            windowsHide: true,
        });
        child.once('error', () => {
            // The connection loop reports a startup failure with the backend log tail.
            onError?.();
        });
        child.unref();
        return child;
    }
    async establish(socket, token) {
        const connection = {
            socket,
            buffer: '',
            pending: new Map(),
            authenticated: false,
            closed: false,
        };
        socket.setEncoding('utf8');
        socket.on('data', (chunk) => {
            connection.buffer += chunk;
            let decoded;
            try {
                decoded = decodeMessages(connection.buffer);
            }
            catch {
                this.drop(connection, new EngineClientError('speech-multi backend sent invalid JSON'));
                return;
            }
            connection.buffer = decoded.rest;
            for (const message of decoded.messages) {
                if (typeof message !== 'object' || message === null)
                    continue;
                const record = message;
                if (record.type === 'response' && typeof record.id === 'number') {
                    const response = message;
                    const pending = connection.pending.get(response.id);
                    if (pending === undefined)
                        continue;
                    connection.pending.delete(response.id);
                    if (response.ok)
                        pending.resolve(response.result);
                    else
                        pending.reject(new EngineClientError(response.error.message, response.error.code));
                }
                else if (record.type === 'event') {
                    const event = message;
                    this.lastEvent = event;
                    for (const listener of this.listeners)
                        listener(event);
                }
            }
        });
        const close = () => {
            this.drop(connection, new EngineClientError('speech-multi backend connection closed'));
        };
        socket.on('close', close);
        socket.on('error', close);
        this.connection = connection;
        try {
            await this.requestOn(connection, {
                type: 'hello',
                token,
                protocol: ENGINE_PROTOCOL_VERSION,
                clientId: this.clientId,
                role: this.role,
            });
            connection.authenticated = true;
            await this.requestOn(connection, { type: 'subscribe' });
        }
        catch (error) {
            this.drop(connection, error instanceof Error ? error : new EngineClientError(errorMessage(error)));
            throw error;
        }
    }
    drop(connection, error) {
        if (connection.closed)
            return;
        connection.closed = true;
        for (const pending of connection.pending.values())
            pending.reject(error);
        connection.pending.clear();
        if (this.connection === connection)
            this.connection = undefined;
        connection.socket.destroy();
    }
    requestOn(connection, request, signal) {
        if (connection.closed)
            return Promise.reject(new EngineClientError('speech-multi backend connection is closed'));
        if (signal?.aborted === true)
            return Promise.reject(new EngineClientError('speech-multi request cancelled'));
        const id = this.nextId;
        this.nextId += 1;
        const message = { ...request, id };
        return new Promise((resolve, reject) => {
            const onAbort = () => {
                this.drop(connection, new EngineClientError('speech-multi request cancelled'));
            };
            if (signal !== undefined)
                signal.addEventListener('abort', onAbort, { once: true });
            const cleanup = () => {
                signal?.removeEventListener('abort', onAbort);
            };
            connection.pending.set(id, {
                resolve: (value) => {
                    cleanup();
                    resolve(value);
                },
                reject: (error) => {
                    cleanup();
                    reject(error);
                },
            });
            connection.socket.write(encodeMessage(message));
        });
    }
    async request(payload, signal) {
        if (this.closed)
            throw new EngineClientError('speech-multi client is closed');
        await this.connect();
        const connection = this.connection;
        if (connection === undefined)
            throw new EngineClientError('speech-multi backend connection is unavailable');
        return await this.requestOn(connection, payload, signal);
    }
    async status() {
        return await this.request({ type: 'status' });
    }
    async prepare() {
        await this.request({ type: 'prepare' });
    }
    async cancel() {
        await this.request({ type: 'cancel' });
    }
    async transcribe(input, signal) {
        return await this.request({
            type: 'transcribe',
            audio: Buffer.from(input.audio).toString('base64'),
            language: input.language,
            ...input.hotwords === undefined ? {} : { hotwords: [...input.hotwords] },
        }, signal);
    }
    /**
     * Ask an already-running backend to release its resident model.
     * Never starts a backend: an absent one has nothing to unload.
     */
    async unloadExisting() {
        if (this.closed)
            return false;
        const hadConnection = this.connection !== undefined && !this.connection.closed;
        let connection = this.connection;
        if (!hadConnection) {
            if (!(await this.connectExisting()))
                return false;
            connection = this.connection;
        }
        if (connection === undefined || connection.closed)
            return false;
        try {
            await this.requestOn(connection, { type: 'unload' });
            return true;
        }
        finally {
            if (!hadConnection)
                this.disconnect();
        }
    }
    /**
     * Drop the active socket without permanently closing this client.
     * Allows an unused provider backend to observe zero connected clients and idle-exit, while
     * keeping this client able to reconnect automatically if the user selects it again later.
     */
    disconnect() {
        const connection = this.connection;
        if (connection === undefined)
            return;
        this.connection = undefined;
        connection.closed = true;
        for (const pending of connection.pending.values())
            pending.reject(new EngineClientError('speech-multi client disconnected'));
        connection.pending.clear();
        connection.socket.destroy();
    }
    /** Ask the backend to shut down; used by tests and maintenance, not by normal client unload. */
    async shutdown() {
        if (this.closed)
            return;
        let connection = this.connection;
        if (connection === undefined || connection.closed) {
            if (!(await this.connectExisting()))
                return;
            connection = this.connection;
        }
        if (connection === undefined || connection.closed) {
            this.close();
            return;
        }
        await this.requestOn(connection, { type: 'shutdown' });
        this.close();
    }
    /** Close the local connection only; the backend keeps serving other clients. */
    close() {
        this.closed = true;
        const connection = this.connection;
        if (connection === undefined)
            return;
        this.connection = undefined;
        connection.closed = true;
        for (const pending of connection.pending.values())
            pending.reject(new EngineClientError('speech-multi client closed'));
        connection.pending.clear();
        connection.socket.destroy();
    }
}
//# sourceMappingURL=client.js.map