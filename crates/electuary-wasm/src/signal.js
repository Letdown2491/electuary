// AbortSignal helpers for signal.rs.

// Watch a signal: `aborted` rejects with its reason once it's aborted. `stop` stops watching and
// settles `aborted`, so a signal kept for many calls doesn't collect a listener from each, and
// what waits on `aborted` is freed.
export function watchAbort(signal) {
  let stop = () => {};
  const aborted = new Promise((resolve, reject) => {
    if (signal.aborted) return reject(signal.reason);
    const onAbort = () => reject(signal.reason);
    signal.addEventListener("abort", onAbort, { once: true });
    stop = () => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    };
  });
  return { aborted, stop };
}

export function newController() {
  return new AbortController();
}
