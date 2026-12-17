/**
 * Executable entry for one provider backend.
 *
 * Started by a client when the provider's socket cannot be reached. A second copy exits quietly
 * when the single-instance lock is already owned.
 */
import { startBackend } from "./backend.js";
async function main() {
    const providerId = process.argv[2];
    const dataRoot = process.argv[3];
    if (providerId === undefined || dataRoot === undefined) {
        process.stderr.write('usage: backend-entry <providerId> <dataRoot>\n');
        process.exit(2);
    }
    const running = await startBackend({
        providerId,
        dataRoot,
        onClosed: () => {
            process.exit(0);
        },
    });
    if (running === undefined)
        process.exit(0);
    let stopping = false;
    const stop = async () => {
        if (stopping)
            return;
        stopping = true;
        await running.close().catch(() => undefined);
        process.exit(0);
    };
    process.on('SIGTERM', () => {
        void stop();
    });
    process.on('SIGINT', () => {
        void stop();
    });
    process.on('uncaughtException', (error) => {
        process.stderr.write(`${error.stack ?? error.message}\n`);
        process.exit(1);
    });
    process.on('unhandledRejection', (reason) => {
        process.stderr.write(`${reason instanceof Error ? reason.stack ?? reason.message : String(reason)}\n`);
        process.exit(1);
    });
}
void main().catch((error) => {
    process.stderr.write(`${error instanceof Error ? error.stack ?? error.message : String(error)}\n`);
    process.exit(1);
});
//# sourceMappingURL=backend-entry.js.map