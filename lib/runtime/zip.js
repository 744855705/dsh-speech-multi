/**
 * Read a zip archive without a system tool.
 *
 * The plugin unpacks two things: model archives, which it already handles itself, and the pinned
 * runtime source, which used to be handed to `unzip`. That works on Linux and macOS and fails on
 * Windows, where no such tool exists, so the extraction failed before the compiler was ever reached.
 * Reading the format directly removes the question of what is installed where.
 *
 * Only what the format guarantees is supported: entries stored as-is or deflated, which is what every
 * archive produced by `git archive`, GitHub's releases and CMake's packaging uses.
 */
import { createWriteStream } from 'node:fs';
import { mkdir, readFile } from 'node:fs/promises';
import { dirname, join, relative, isAbsolute } from 'node:path';
import { inflateRawSync } from 'node:zlib';
/** Signature that starts a local file header. */
const LOCAL_HEADER = 0x04034b50;
/** Signature that starts a central directory entry. */
const CENTRAL_HEADER = 0x02014b50;
/** Signature that starts the end-of-central-directory record. */
const END_OF_DIRECTORY = 0x06054b50;
/**
 * Find the end-of-central-directory record.
 *
 * It sits at the end, after a comment of up to 64 KiB, so the search walks backwards from the tail.
 * @param buffer - the whole archive.
 * @returns offset of the record, or undefined when the file is not a zip.
 */
function findEndOfDirectory(buffer) {
    const earliest = Math.max(0, buffer.length - 0xffff - 22);
    for (let offset = buffer.length - 22; offset >= earliest; offset -= 1) {
        if (buffer.readUInt32LE(offset) === END_OF_DIRECTORY)
            return offset;
    }
    return undefined;
}
/**
 * Read every member of a zip archive.
 * @param archive - path to the archive.
 * @returns members in archive order.
 * @throws when the file is not a zip, or uses a compression the reader does not implement.
 */
export async function readZip(archive) {
    const buffer = await readFile(archive);
    const end = findEndOfDirectory(buffer);
    if (end === undefined)
        throw new Error(`${archive} is not a zip archive`);
    const count = buffer.readUInt16LE(end + 10);
    const directoryOffset = buffer.readUInt32LE(end + 16);
    if (directoryOffset === 0xffffffff || count === 0xffff) {
        throw new Error(`${archive} uses the zip64 format, which speech-multi does not read`);
    }
    const entries = [];
    let cursor = directoryOffset;
    for (let index = 0; index < count; index += 1) {
        if (cursor + 46 > buffer.length || buffer.readUInt32LE(cursor) !== CENTRAL_HEADER) {
            throw new Error(`${archive} has a damaged central directory at entry ${index}`);
        }
        const method = buffer.readUInt16LE(cursor + 10);
        const compressedSize = buffer.readUInt32LE(cursor + 20);
        const nameLength = buffer.readUInt16LE(cursor + 28);
        const extraLength = buffer.readUInt16LE(cursor + 30);
        const commentLength = buffer.readUInt16LE(cursor + 32);
        const localOffset = buffer.readUInt32LE(cursor + 42);
        const name = buffer.toString('utf8', cursor + 46, cursor + 46 + nameLength);
        cursor += 46 + nameLength + extraLength + commentLength;
        if (name.endsWith('/'))
            continue;
        if (compressedSize === 0xffffffff || localOffset === 0xffffffff) {
            throw new Error(`${archive} entry ${name} needs the zip64 extra field, which speech-multi does not read`);
        }
        if (buffer.readUInt32LE(localOffset) !== LOCAL_HEADER) {
            throw new Error(`${archive} has a damaged local header for ${name}`);
        }
        const localNameLength = buffer.readUInt16LE(localOffset + 26);
        const localExtraLength = buffer.readUInt16LE(localOffset + 28);
        const start = localOffset + 30 + localNameLength + localExtraLength;
        const raw = buffer.subarray(start, start + compressedSize);
        if (method === 0) {
            entries.push({ name, data: raw });
            continue;
        }
        if (method !== 8)
            throw new Error(`${archive} entry ${name} uses unsupported compression ${method}`);
        entries.push({ name, data: inflateRawSync(raw) });
    }
    return entries;
}
/**
 * Expand a zip archive into a directory.
 *
 * Entries that would escape the destination are refused rather than trusted: an archive is data, and
 * a name containing `..` or an absolute path would write outside the tree it was expanded into.
 * @param archive - path to the archive.
 * @param destination - directory to expand into.
 * @returns the number of files written.
 * @throws when an entry escapes the destination or cannot be written.
 */
export async function extractZip(archive, destination) {
    const entries = await readZip(archive);
    for (const entry of entries) {
        const target = join(destination, entry.name);
        const escaped = relative(destination, target);
        if (escaped.length === 0 || escaped.startsWith('..') || isAbsolute(escaped)) {
            throw new Error(`${archive} contains an entry that escapes the destination: ${entry.name}`);
        }
        await mkdir(dirname(target), { recursive: true });
        await new Promise((resolve, reject) => {
            const stream = createWriteStream(target);
            stream.once('error', reject);
            stream.once('finish', () => {
                resolve();
            });
            stream.end(Buffer.from(entry.data));
        });
    }
    return entries.length;
}
//# sourceMappingURL=zip.js.map