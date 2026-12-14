const listeners = new Set<FrameRequestCallback>();
let request: number | undefined;

function schedule() {
  if (request === undefined && listeners.size) request = requestAnimationFrame(tick);
}

function tick(time: number) {
  request = undefined;
  for (const listener of listeners) listener(time);
  schedule();
}

/** Live views and playback clocks share a single browser frame. */
export function onFrame(listener: FrameRequestCallback) {
  listeners.add(listener);
  schedule();
  return () => {
    listeners.delete(listener);
    if (!listeners.size && request !== undefined) {
      cancelAnimationFrame(request);
      request = undefined;
    }
  };
}
