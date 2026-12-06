function isLocalIpv4(first: number, second: number): boolean {
  return first === 0 || first === 10 || first === 127 ||
    (first === 100 && second >= 64 && second <= 127) ||
    (first === 169 && second === 254) ||
    (first === 172 && second >= 16 && second <= 31) ||
    (first === 192 && second === 168);
}

export function parseHttpsImageUrl(src: string): URL | undefined {
  try {
    const url = new URL(src);
    if (url.protocol === "https:") return url;
  } catch {
    return;
  }
}

export function remoteImageUrl(src: string): string | undefined {
  const url = parseHttpsImageUrl(src);
  if (!url) return;

  // The URL parser normalizes alternate IPv4 spellings and compresses IPv6 literals.
  const host = url.hostname.replace(/\.$/, "");
  if (host === "localhost" || host.endsWith(".localhost") || host === "local" || host.endsWith(".local")) return;
  const ipv4 = /^(\d+)\.(\d+)\.\d+\.\d+$/.exec(host);
  if (ipv4 && isLocalIpv4(Number(ipv4[1]), Number(ipv4[2]))) return;
  if (host === "[::]" || host === "[::1]" || /^\[(?:f[cd][\da-f]{2}|fe[89a-f][\da-f]):/.test(host)) return;
  // In compressed IPv6, a zero high word can disappear into ::.
  const embedded = /^\[(?:::|::ffff:(?:0:)?|64:ff9b::)([\da-f]+):[\da-f]+\]$/.exec(host);
  if (embedded || /^\[(?:64:ff9b)?::[\da-f]*\]$/.test(host)) {
    const word = Number.parseInt(embedded?.[1] ?? "0", 16);
    if (isLocalIpv4(word >> 8, word & 0xff)) return;
  }
  return url.href;
}
