/** Executable entry for the IME helper. */
import { runCli } from './cli.ts'

void runCli().catch((error: unknown) => {
  process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`)
  process.exit(1)
})
