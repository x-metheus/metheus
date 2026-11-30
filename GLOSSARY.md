# Metheus

Metheus lets people work with persistent assistants on a local or remote Agent Daemon.

## Language

**Bot**

A named personal assistant with an ongoing job and one continuous **Conversation**. The user can change its job in chat.

**Agent**

The executor for a **Bot** that handles its messages and coordinates its ongoing work.

**Subagent**

An **Agent** that another **Agent** starts to carry out delegated work and report back.

**Scheduled Task**

Saved instructions for a **Bot** to carry out at a specified time or on a recurring schedule.

**Run**

One execution of a **Scheduled Task** for a particular scheduled occurrence.

**Agent Daemon**

The service that runs **Agents** and connects them to desktop clients. It can run on the same computer as a client or on a remote host.

**Daemon Instance Root**

The directory on the host that holds one **Agent Daemon** instance’s configuration and managed files.

**Agent Workspace**

The directory on the **Agent Daemon** host that serves as the shared root for file operations by all of its **Bots**.

**Conversation**

The continuous exchange of messages between the user and one **Bot**.

**Message History**

The original messages in a **Conversation**.

**UserMemory**

The user's explicitly stated facts and standing preferences, shared by all **Bots** on the same **Agent Daemon**.

**Observational Memory**

A summary of earlier messages in one **Conversation** that helps its **Agent** maintain continuity.

**Recall**

A **Bot**'s on-demand retrieval of earlier original messages and their sources.

**Provider Configuration**

A saved pairing of a model provider and a selected model for an **Agent Daemon**. An **Agent Daemon** can keep configurations for multiple providers.

**Target Device**

A device paired with the **Agent Daemon** that the user names in a **Conversation** as the place to carry out an operation.

**MCP App Store**

The settings area for discovering official MCPs and managing official and **Custom MCPs** shared by **Bots** on an **Agent Daemon**. Official entries are provided or endorsed by their service providers.

**Custom MCP**

An MCP entry created by the user or a **Bot** that appears in the **MCP App Store**.

**MCP Connection**

A configured way for the **Agent Daemon** to use an entry in the **MCP App Store**, optionally authorized for a specific third-party account or workspace.

**MCP Tool Permission**

The permission setting for a group of tools in one **MCP App Store** entry, shared across its **MCP Connections**.

**Bot Approval Rule**

A user-authored instruction that tells **Bots** when an operation under automatic review should ask for approval or proceed without asking.
