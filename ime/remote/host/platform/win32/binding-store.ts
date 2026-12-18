/**
 * The bridge between the voice helper's GATT connection and the key helper's
 * ETW filter, for the one batch whose reports only arrive over ETW.
 *
 * The voice helper learns its HCI connection handle from its own subscription
 * writes and publishes it here. The key helper waits for that handle so it can
 * ignore every other connected remote — attribution is by the selected link,
 * never by report shape or firmware type.
 */
export class AddressBindings {
  private readonly generations = new Map<string, number>()
  private readonly handles = new Map<string, number>()
  private readonly waiters = new Map<string, Set<(handle: number | null) => void>>()

  /**
   * Start a new voice connection for an address, invalidating the old handle.
   * @param address - canonical Bluetooth address.
   * @returns the generation this connection must quote when publishing.
   */
  begin(address: string): number {
    const generation = (this.generations.get(address) ?? 0) + 1
    this.generations.set(address, generation)
    this.handles.delete(address)
    return generation
  }

  /**
   * Publish the handle of the current voice connection and release key waiters.
   * @param address - canonical address.
   * @param handle - HCI connection handle from ETW.
   * @param generation - value returned by {@link begin}; stale helpers are ignored.
   */
  publish(address: string, handle: number, generation: number): void {
    if (this.generations.get(address) !== generation) return
    this.handles.set(address, handle)
    const waiting = this.waiters.get(address)
    if (waiting === undefined) return
    this.waiters.delete(address)
    for (const resolve of waiting) resolve(handle)
  }

  /**
   * Drop the handle of a connection that ended, leaving later waiters waiting
   * for the reconnect that replaces it.
   * @param address - canonical address.
   * @param generation - the ended connection's generation.
   */
  forget(address: string, generation: number): void {
    if (this.generations.get(address) === generation) this.handles.delete(address)
  }

  /**
   * Resolve when the current voice connection has a handle.
   * @param address - canonical address.
   * @param timeoutMs - how long to wait before declaring the link unavailable.
   * @returns the handle, or null on timeout.
   */
  wait(address: string, timeoutMs = 12_000): Promise<number | null> {
    const ready = this.handles.get(address)
    if (ready !== undefined) return Promise.resolve(ready)
    return new Promise(resolve => {
      const waiting = this.waiters.get(address) ?? new Set<(handle: number | null) => void>()
      const done = (handle: number | null): void => {
        clearTimeout(timer)
        waiting.delete(done)
        resolve(handle)
      }
      const timer = setTimeout(() => done(null), timeoutMs)
      waiting.add(done)
      this.waiters.set(address, waiting)
    })
  }
}
