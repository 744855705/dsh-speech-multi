/** A parsed archive member, before it is written. */
export interface ZipEntry {
    /** Path inside the archive, with forward slashes. */
    readonly name: string;
    /** Uncompressed bytes. */
    readonly data: Uint8Array;
}
/**
 * Read every member of a zip archive.
 * @param archive - path to the archive.
 * @returns members in archive order.
 * @throws when the file is not a zip, or uses a compression the reader does not implement.
 */
export declare function readZip(archive: string): Promise<ZipEntry[]>;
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
export declare function extractZip(archive: string, destination: string): Promise<number>;
