// Wait for a request to reach the transport before choosing when to answer it.
export function deferredResponse<T = void>() {
  const started = Promise.withResolvers<void>();
  const response = Promise.withResolvers<T>();
  return {
    started: started.promise,
    request() {
      started.resolve();
      return response.promise;
    },
    resolve: response.resolve,
  };
}
