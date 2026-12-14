# Allow plain HTTP for paired devices on private networks

## Status

Accepted. Amends the remote HTTPS requirement in [ADR 0017](0017-rig-agent-daemon.md) and [ADR 0022](0022-credential-vault-boundaries.md).

## Decision

Requiring a trusted certificate kept people from reaching a daemon in a container on the same computer or elsewhere on their LAN. The **Agent Daemon** therefore has one remote listener with optional TLS: HTTPS when a certificate is configured, plain HTTP otherwise. It serves the same paired-device routes either way. Administrative routes remain on the loopback listener. Without TLS, the daemon accepts a connection only when both its peer and local addresses are private: loopback, RFC 1918, `100.64.0.0/10` (used by Tailscale), link-local or IPv6 unique local. The desktop app accepts `http://` for private IP addresses and for host names, and requires `https://` for public IP addresses. One shared function classifies the addresses for both sides. T3 Code and Orca filter plain connections the same way.

## Considered Options

- **Certificate pinning with a self-signed certificate delivered in the pairing link.** Rejected as more machinery than the LAN case needs.
- **HTTPS only, with Tailscale certificates for cross-device use.** Rejected because it still requires per-host certificate setup.

## Consequences

Anyone who can observe the private network can read the device token and the traffic, including input sent during **Takeover**. The token then controls the **Bots** and, through `shell`, the host. Delivering **Vault Credentials** to a **Target Device** shell still requires a TLS connection, so it is unavailable over plain HTTP. Docker's userland proxy rewrites the peer to a bridge address. A container port published on a public interface therefore passes the private-address check.
