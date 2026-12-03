import { getShell } from "./shell.ts";

/** Diagnose connection failures without changing the page's fetch implementation. */
export const serviceFetch = (async (input: string | URL | Request, options?: RequestInit) => {
  try { return await globalThis.fetch(input, options); }
  catch (error) {
    const url = new URL(input instanceof Request ? input.url : String(input));
    const method = options?.method ?? (input instanceof Request ? input.method : "GET");
    const isConnectionProbe = (url.pathname === "/health" && method === "GET")
      || (url.pathname === "/api/pairing/exchange" && method === "POST");
    if (url.protocol === "https:" && isConnectionProbe && !options?.signal?.aborted
      && await getShell().service.certificateUntrusted(url.origin).catch(() => false)) {
      const certificateError = new Error("The Service TLS certificate is not trusted. Install a trusted certificate for the Service.");
      certificateError.name = "TlsCertificateError";
      throw certificateError;
    }
    throw error;
  }
}) as typeof fetch;
