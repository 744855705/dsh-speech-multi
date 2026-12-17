/** Append-only backend log file with a size cap; used for diagnostics and startup failures. */
import { appendFile, mkdir, readFile, rename, stat } from 'node:fs/promises';
import { dirname } from 'node:path';
/** One log writer; writes are serialized so lines never interleave. */
export class BackendLogger {
    path;
    maxBytes;
    queue = Promise.resolve();
    constructor(path, maxBytes) {
        this.path = path;
        this.maxBytes = maxBytes;
    }
    info(message) {
        this.write('INFO', message);
    }
    warn(message, error) {
        this.write('WARN', error === undefined ? message : `${message}: ${error instanceof Error ? error.message : String(error)}`);
    }
    debug(message) {
        this.write('DEBUG', message);
    }
    /** Wait for already-queued writes to reach disk. */
    async flush() {
        await this.queue;
    }
    write(level, message) {
        const line = `${new Date().toISOString()} ${level} ${message.slice(0, 8_000)}\n`;
        this.queue = this.queue.then(async () => {
            try {
                await mkdir(dirname(this.path), { recursive: true });
                try {
                    const info = await stat(this.path);
                    if (info.size > this.maxBytes)
                        await rename(this.path, `${this.path}.1`).catch(() => undefined);
                }
                catch {
                    // First write or an unreadable size; append will surface a real filesystem error.
                }
                await appendFile(this.path, line, 'utf8');
            }
            catch {
                // Diagnostics must never take the engine down.
            }
        });
    }
}
/**
 * Read the tail of a backend log for a client-side startup error.
 * @param path - log file path.
 * @param bytes - maximum trailing bytes.
 * @returns the readable tail, or an empty string.
 */
export async function logTail(path, bytes = 4_000) {
    try {
        const text = await readFile(path, 'utf8');
        return text.slice(-bytes);
    }
    catch {
        return '';
    }
}
//# sourceMappingURL=backend-log.js.map