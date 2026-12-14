<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/metheus-icon-dark.svg">
  <img src="docs/assets/metheus-icon.svg" alt="Metheus logo" width="128" height="128">
</picture>

# Metheus

### The fire stays lit.

Metheus runs AI Bots on hardware you own. Give each one a name and a job,<br>
and it keeps working in a single Conversation that never resets.

[![License: MIT](https://img.shields.io/badge/License-MIT-183D32?style=flat-square)](LICENSE)
![Platforms: Linux, macOS, Windows](https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-0A0A0A?style=flat-square)
![Status: early development](https://img.shields.io/badge/status-early%20development-FF3301?style=flat-square)

[Features](#features) · [How it works](#how-it-works) · [Get started](#get-started) · [Develop](DEVELOPMENT.md)

</div>

---

Most AI chats start from zero every time. Metheus gives you **Bots**: named teammates with a standing job and a single Conversation that never resets. Tell a Bot what you need once, correct it while it works, and come back tomorrow to the same thread. It remembers what matters, keeps watch on a schedule, and asks before it touches your files.

## Features

- **One Bot, one Conversation.** No more new chats. Each Bot keeps a stable identity and history. Set its ongoing duties in plain language, and redirect it while it runs.
- **Works while you're away.** Scheduled Tasks run on a time rule or event. Lightweight Prechecks watch for changes without spending model calls, and wake the Bot only when something needs a decision.
- **Remembers what matters.** Facts and preferences you state are shared by all your Bots. Each Conversation keeps a running summary, and Bots can recall earlier messages with their sources.
- **Acts on your devices, with your approval.** Attach files, or just say *"Find the contract in Documents on the Mac mini."* Your Bot follows your approval rules on both the host and paired devices. Sending credentials to a device also requires HTTPS and confirmation on that device.
- **Delegates and reports back.** A Bot can hand work to Subagents and bring the results back to the same Conversation.
- **Connects to your tools.** Add official or custom MCP servers from the built-in MCP App Store, with permission controls for each one.
- **Keeps secrets out of the model.** Saved credentials live in the Credential Vault, and one-time secrets expire after use. Neither reaches the model or the Message History.
- **Your models, your machine.** Bring your own provider keys and pick models in Settings. Conversations and memory are stored on the host you choose.
- **Speaks your language.** The desktop is available in English, 简体中文, 繁體中文, and 日本語.

## How it works

```mermaid
flowchart LR
  desktop["Metheus desktop<br/>Linux · macOS · Windows"]
  daemon["Agent Daemon<br/>your computer or a server"]
  models["Model providers"]
  tools["MCP tools · Web Search"]

  desktop <-- "pairing · private HTTP or HTTPS" --> daemon
  daemon --> models
  daemon --> tools
```

Metheus has two parts. The **desktop app** is where you chat, approve operations, and change settings. The **Agent Daemon** runs your Bots and keeps their Conversations, memory, schedules, and credentials.

The desktop can start a daemon on the same computer, or connect to one running elsewhere, such as a home server or an always-on Mac mini. Every desktop paired with the same daemon sees the same Bots and history.

## Get started

> [!NOTE]
> Metheus is in early development. Desktop installers and standalone daemon downloads are tracked in the [first release checklist](https://github.com/x-metheus/metheus/issues/31). Until then, run it from source.

1. **Run Metheus.** Follow [DEVELOPMENT.md](DEVELOPMENT.md#quick-start) to build and open the desktop app.
2. **Connect to an Agent Daemon.** Let the desktop start one locally, or enter the address and one-time pairing code of a daemon running elsewhere. The desktop stores its credential in your OS keychain.
3. **Add a model.** Open Settings and configure a model provider.
4. **Create a Bot.** Give it a name and a job, and start talking.

The [official Linux container](deploy/agent-daemon/README.md) serves HTTP on port 8766 by default. Publish it on loopback for a desktop on the same computer or on a trusted private interface for LAN access. Pairings persist across image replacements when you keep the same storage. Plain HTTP exposes device tokens and traffic to anyone who can observe the network. Configure [HTTPS](apps/agent-daemon/README.md) for encryption, public IP addresses or Vault credential delivery to a Target Device shell.

## Contributing

Issues and pull requests are welcome. Start with [DEVELOPMENT.md](DEVELOPMENT.md) for setup, architecture, checks, and project conventions.

## License

[MIT](LICENSE) · Copyright © 2026 ColinShen
