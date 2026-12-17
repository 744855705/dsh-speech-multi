/**
 * The small slice of the subprocess service the engine's ONNX worker needs.
 *
 * The plugin gets this from DeepSeek Harness; the standalone backend has no harness, so it
 * implements the same shape with Node's own `child_process`. Only the modes the worker actually
 * uses are supported, and unsupported combinations fail loudly instead of silently changing
 * behaviour.
 */
import { spawn as spawnChild } from 'node:child_process';
/** Bounded tail of one collected stream. */
class Collect {
    limit;
    text = '';
    total = 0;
    truncated = false;
    constructor(limit) {
        this.limit = limit;
    }
    append(chunk) {
        const value = chunk.toString('utf8');
        this.total += Buffer.byteLength(value);
        this.text += value;
        let bytes = Buffer.byteLength(this.text);
        while (bytes > this.limit && this.text.length > 1) {
            this.truncated = true;
            const excess = bytes - this.limit;
            let cut = 0;
            let cutBytes = 0;
            while (cut < this.text.length && cutBytes < excess) {
                const code = this.text.codePointAt(cut);
                const size = code === undefined ? 1 : code > 0xffff ? 4 : 1;
                cut += size;
                cutBytes += Buffer.byteLength(this.text.slice(cut - size, cut));
            }
            this.text = this.text.slice(cut);
            bytes = Buffer.byteLength(this.text);
        }
    }
    reader() {
        return {
            readFrom: (offset) => ({
                text: this.text,
                nextOffset: this.total,
                lossy: this.truncated || offset < this.total - Buffer.byteLength(this.text),
            }),
        };
    }
}
function childEnvironment(extra) {
    const merged = { ...process.env };
    for (const [key, value] of Object.entries(extra ?? {})) {
        if (value === undefined)
            delete merged[key];
        else
            merged[key] = value;
    }
    return merged;
}
function stdioMode(spec) {
    return typeof spec === 'object' ? 'pipe' : spec;
}
/**
 * Spawn one child process with the handle shape the worker provider expects.
 * @param spec - fully specified argv, cwd and stdio.
 * @returns a live handle.
 */
export function spawnStandalone(spec) {
    if (spec.stdio.control === 'pipe')
        throw new Error('speech-multi standalone subprocess does not support a control channel');
    const stdoutCollect = typeof spec.stdio.stdout === 'object' ? new Collect(spec.stdio.stdout.maxBytes) : undefined;
    const stderrCollect = typeof spec.stdio.stderr === 'object' ? new Collect(spec.stdio.stderr.maxBytes) : undefined;
    const child = spawnChild(spec.argv[0] ?? '', spec.argv.slice(1), {
        cwd: spec.cwd,
        env: childEnvironment(spec.env),
        stdio: [
            spec.stdio.stdin === 'ignore' ? 'ignore' : 'pipe',
            stdioMode(spec.stdio.stdout),
            stdioMode(spec.stdio.stderr),
        ],
        windowsHide: true,
    });
    if (spec.stdio.stdin !== 'ignore' && spec.stdio.stdin !== 'pipe') {
        child.stdin?.end(spec.stdio.stdin.data);
    }
    child.stdout?.on('data', (chunk) => {
        stdoutCollect?.append(chunk);
    });
    child.stderr?.on('data', (chunk) => {
        stderrCollect?.append(chunk);
    });
    const done = new Promise((resolve) => {
        let settled = false;
        const settle = (outcome) => {
            if (settled)
                return;
            settled = true;
            resolve(outcome);
        };
        child.once('close', (code, signal) => {
            settle({ exitCode: code, signal });
        });
        child.once('error', () => {
            settle({ exitCode: null, signal: null });
        });
    });
    let terminated = false;
    const terminate = () => {
        if (terminated)
            return;
        terminated = true;
        try {
            child.kill('SIGTERM');
        }
        catch {
            // The process may have exited between the exit observation and the signal.
        }
        const timer = setTimeout(() => {
            try {
                child.kill('SIGKILL');
            }
            catch {
                // Already gone.
            }
        }, Math.max(1, spec.graceMs));
        timer.unref?.();
    };
    const abort = () => {
        terminate();
    };
    if (spec.signal !== undefined) {
        if (spec.signal.aborted)
            terminate();
        else
            spec.signal.addEventListener('abort', abort, { once: true });
    }
    return {
        stdin: spec.stdio.stdin === 'ignore' ? undefined : child.stdin ?? undefined,
        stdout: spec.stdio.stdout === 'pipe' ? child.stdout ?? undefined : undefined,
        stderr: spec.stdio.stderr === 'pipe' ? child.stderr ?? undefined : undefined,
        control: undefined,
        collected: {
            ...stdoutCollect === undefined ? {} : { stdout: stdoutCollect.reader() },
            ...stderrCollect === undefined ? {} : { stderr: stderrCollect.reader() },
        },
        done,
        terminate,
        waitForExit: async (signal) => {
            if (signal?.aborted === true)
                return false;
            return await new Promise((resolve) => {
                let settled = false;
                const finish = (value) => {
                    if (settled)
                        return;
                    settled = true;
                    signal?.removeEventListener('abort', onAbort);
                    resolve(value);
                };
                const onAbort = () => finish(false);
                signal?.addEventListener('abort', onAbort, { once: true });
                void done.then(() => finish(true));
            });
        },
    };
}
/**
 * Build the Context-shaped object the existing providers expect.
 * @param logger - where provider diagnostics go.
 * @returns object with `logger` and `subprocess.spawn`.
 */
export function standaloneContext(logger) {
    return {
        logger,
        subprocess: {
            spawn: (spec) => spawnStandalone(spec),
        },
    };
}
//# sourceMappingURL=standalone-subprocess.js.map