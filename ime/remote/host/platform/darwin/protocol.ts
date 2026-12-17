/**
 * The helper's line protocol.
 *
 * The rules themselves live in `host/core/link/line-protocol.ts`: both platforms
 * speak this protocol, so the framing cannot belong to one of them. This module
 * stays so the existing importers keep naming the same path.
 */
export * from '../../core/link/line-protocol.ts'
