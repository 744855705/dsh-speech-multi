/**
 * Read a JSON state file, treating absence and damage as an empty record.
 * @param path - absolute path.
 * @returns the parsed value, or undefined when missing or unreadable.
 */
export declare function readJsonState<T>(path: string): Promise<T | undefined>;
/**
 * Write a JSON state file atomically.
 * @param path - absolute path.
 * @param value - JSON-serializable value.
 */
export declare function writeJsonState(path: string, value: unknown): Promise<void>;
