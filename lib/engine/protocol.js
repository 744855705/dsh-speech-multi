/** Wire types for the provider backend's local IPC. */
import { createHash } from 'node:crypto';
import { join } from 'node:path';
/** Protocol revision; a client refuses a backend that speaks another one. */
export const ENGINE_PROTOCOL_VERSION = 1;
/**
 * Resolve the stable endpoint of one (dataRoot, providerId) backend.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @param platform - host platform.
 * @returns socket/pipe address and metadata paths.
 */
export function engineEndpoint(dataRoot, providerId, platform = process.platform) {
    const hash = createHash('sha256').update(`${dataRoot}\0${providerId}`).digest('hex').slice(0, 24);
    const runDirectory = join(dataRoot, 'run');
    return {
        dataRoot,
        providerId,
        hash,
        runDirectory,
        address: platform === 'win32' ? `\\\\.\\pipe\\dsh-speech-${hash}` : join(runDirectory, `${hash}.sock`),
        lockPath: join(runDirectory, `${hash}.lock`),
        logPath: join(dataRoot, 'logs', `engine-${providerId.replace(/[^A-Za-z0-9._-]/gu, '_')}.log`),
    };
}
/** Encode one line-delimited message. */
export function encodeMessage(message) {
    return `${JSON.stringify(message)}\n`;
}
/**
 * Extract complete newline-delimited messages from a growing buffer.
 * @param buffer - accumulated text.
 * @returns parsed messages and the unconsumed remainder.
 */
export function decodeMessages(buffer) {
    const messages = [];
    let start = 0;
    for (;;) {
        const end = buffer.indexOf('\n', start);
        if (end < 0)
            break;
        const line = buffer.slice(start, end).trim();
        start = end + 1;
        if (line.length === 0)
            continue;
        messages.push(JSON.parse(line));
    }
    return { messages, rest: buffer.slice(start) };
}
//# sourceMappingURL=protocol.js.map