import { useRef } from "react";

/** Prevent overlapping mutation calls before TanStack's pending state reaches the UI. */
export function useMutationGuard() {
  const inFlight = useRef(false);

  return {
    isRunning: () => inFlight.current,
    async run(mutate: () => Promise<unknown>) {
      if (inFlight.current) return;
      inFlight.current = true;
      let pending: Promise<unknown>;
      try {
        pending = mutate();
      } catch (error) {
        // A synchronous failure never reached the mutation, so nothing else reports it.
        inFlight.current = false;
        throw error;
      }
      try {
        await pending;
      } catch {
        // The mutation exposes its error to the caller.
      } finally {
        inFlight.current = false;
      }
    },
  };
}
