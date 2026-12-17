/** CrispASR server arguments for one X-ASR provider variant. */
import type { XasrDevice, XasrPaths } from './spec.ts'

/**
 * Build the arguments for one resident X-ASR server.
 *
 * The CPU provider disables the GPU explicitly so a machine with a card still runs the chosen
 * variant on the processor; the GPU provider lets CrispASR pick its compiled device. Warm-up is
 * skipped because the first request pays it either way and the model stays loaded afterwards.
 * @param paths - CrispASR binary and X-ASR GGUF.
 * @param port - loopback port to listen on.
 * @param threads - CPU threads.
 * @param device - processor or GPU execution.
 * @returns arguments after the executable name.
 */
export function xasrServerArguments(paths: XasrPaths, port: number, threads: number, device: XasrDevice): string[] {
  return [
    '--server',
    '--backend', 'xasr',
    '-m', paths.model,
    '--host', '127.0.0.1',
    '--port', String(port),
    '-t', String(threads),
    ...device === 'cpu' ? ['--no-gpu'] : [],
    '--no-warmup',
  ]
}
