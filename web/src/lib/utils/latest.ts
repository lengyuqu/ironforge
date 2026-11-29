export type LatestCheck = (() => boolean) & { readonly signal: AbortSignal };

/**
 * Sequence + AbortController guard for async loads so superseded requests are
 * aborted at the network layer and late responses never overwrite newer state.
 */
export function createLatest() {
  let seq = 0;
  let controller: AbortController | null = null;
  return {
    /** Call at the start of a load; aborts any previous load and returns a staleness check + AbortSignal. */
    begin(): LatestCheck {
      controller?.abort();
      const nextController = new AbortController();
      controller = nextController;
      const id = ++seq;
      return Object.assign(() => id === seq, { signal: nextController.signal });
    },
    invalidate() {
      seq++;
      controller?.abort();
      controller = null;
    },
  };
}
