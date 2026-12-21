# Metheus

Metheus lets people work with persistent assistants on a local or remote Agent Daemon.

## Language

**Bot**

A named personal assistant with an ongoing job and one continuous **Conversation**. The user can change its job in chat.

**Pinned Bot**

A **Bot** the user keeps at the top of the Bot list on every desktop paired with the same **Agent Daemon**.
_Avoid_: favorite, essential

**Space**

A user-named group of **Bots**, shown one at a time in the Bot list. Every **Bot** belongs to exactly one **Space**, and the built-in Home holds any **Bot** the user has not placed in another. A **Space** only organizes the list: its **Bots** still share **UserMemory**, the **Credential Vault**, and the **Agent Workspace** with every other **Bot** on the **Agent Daemon**.
_Avoid_: workspace, folder, section

**Bot Avatar**

The visual identity of a **Bot**. Its expressions and movements communicate what the **Bot** is doing and when it needs the user’s attention.

**Avatar Style**

A family of **Bot Avatars** with a shared visual design and characteristic movements. Two cats with different ears and fur colors can share one **Avatar Style**.

**Avatar Variant**

One of the alternative forms of a particular part within an **Avatar Style**, such as round or pointed ears.

**Avatar Palette**

A coordinated set of colors for the parts of a **Bot Avatar**, including its background when present.

**Avatar Personality**

The characteristic way a **Bot Avatar** moves, such as how often it blinks or how energetically it responds. It is independent of the **Bot**’s duties and the meaning of its current activity.

**Agent**

The executor for a **Bot** that handles its messages and coordinates its ongoing work.

**Subagent**

An **Agent** that another **Agent** starts to carry out delegated work and report back.

**Delegation**

A request from an **Agent** to a **Subagent** to carry out work. The same **Subagent** can have several outstanding requests from that **Agent**.

**Subagent Report**

A **Subagent**’s response to the **Agent** that delegated work to it. A single report can resolve several **Delegations** and can indicate success or failure.

**Bot Collaboration**

Work that independent **Bots** do together for the user. Each **Bot** keeps its own duties and permissions.

**Collaboration Request**

A user-authorized question or task that one **Bot** sends to another **Bot**. The user can follow its progress and cancel it.

**Collaboration Response**

An answer and its sources, or an explanation of why the receiving **Bot** could not complete a **Collaboration Request**.

**Tool Discovery**

The process by which an **Agent** finds built-in tools and tools from **MCP Connections** and learns how to use the ones it needs for the current turn. Discovery grants no permission to run a tool.

**Tool Visibility**

The set of tools presented to an **Agent** during the current turn. Visibility alone grants no permission to run a tool.

**Tool Discovery History**

An **Agent**’s bounded record of identifiers for tools it recently loaded successfully. The record helps rank search results, grants no **Tool Visibility** and expires with the **Agent**.

**Core Tool**

A tool offered to an eligible **Agent** from the start of each turn without prior **Tool Discovery**.

**Scheduled Task**

A saved plan for a **Bot** that specifies its **Trigger** and what work to do during a **Run**.

**Trigger**

The time rule or event that can start a **Scheduled Task**.

**Precheck**

An optional check that detects changes without a model. When it detects a change, it passes the finding to the **Bot** for a decision.

**Action**

The stage of a **Run** in which a **Bot** uses a model to decide how to respond to a **Trigger** or **Precheck** finding and carries out any follow-up.

**Run**

One execution of a **Scheduled Task**, beginning when a **Trigger** is accepted and ending after its applicable stages finish or the execution stops.

**Agent Daemon**

The service that runs **Agents** and connects them to desktop clients. It can run on the same computer as a client or on a remote host.
_Avoid_: Service, Service Host

**Daemon Home**

The single directory on the host that holds the **Agent Daemon**’s configuration, state, and default **Agent Workspace**.
_Avoid_: Daemon Instance Root, instance root

**Managed Agent Daemon**

A local **Agent Daemon** that the desktop on the same computer started and can stop. An **Agent Daemon** started any other way is never managed, even when it runs locally.
_Avoid_: desktop daemon, bundled daemon, owned daemon

**Agent Workspace**

The shared directory the **Agent Daemon** manages for all its **Bots**, with a default working folder for each **Bot** that other **Bots** can also access. Its files remain available to the running **Agent Daemon** even while the **Bot Computer** is off.

**Bot Library**

The collection of files, images, and saved sources belonging to one **Bot**. It includes attachments from its **Conversation** and items saved directly to the collection.

**Library Snapshot**

A fixed copy of a source as it appeared when saved to a **Bot Library**. Later changes to the original leave the copy unchanged.

**Workspace Link**

An explicitly authorized reference from a **Bot Library** to a file in the shared **Agent Workspace**. The **Bot** can follow changes to that file while the authorization remains valid.

**Bot Computer**

The optional persistent Linux computer shared by all **Bots** on one **Agent Daemon**, where they normally work unless the user specifies a **Target Device**. It has one shared Linux account, software environment, port space and command-line sign-in environment. Each **Bot** has its own **Bot Screen** and browser profile, but the computer is not a system-level isolation boundary between Bots.

**Guest Task Scope**

The controlled component inside the **Bot Computer** that receives one authorized task, starts its work, manages ordinary descendants, handles cancellation and timeout, waits for cleanup, and returns a structured cleanup receipt. It is the task-level process boundary for a shared Bot Computer. It is not a shell wrapper, and a missing or inconclusive receipt leaves the task unresolved.

**Cleanup Unconfirmed**

The state of a task whose **Guest Task Scope** did not return a complete, valid cleanup receipt, or reported a process outside its guarantee. The **Agent Daemon** treats the task as having an unknown outcome, prevents automatic Box idle shutdown, and does not replay or retarget the operation.

**Bot Screen**

The independent graphical desktop of one **Bot** on the **Bot Computer**. The user can watch the **Bot** work in several windows at once or take control of the screen. Input, pop-ups, and takeover on one screen must leave every other **Bot** free to use its own screen.

**Takeover**

The period when the user controls a **Bot Screen** and its **Bot** pauses computer operations and observation across all its tasks. It lasts until the user explicitly hands control back, even if they disconnect.

**Conversation**

The continuous exchange of messages between the user and one **Bot**. As in a chat between people, each message appears only once its author has finished writing it.
_Avoid_: streamed reply, typing out

**Message History**

The ordered record of original messages in a **Conversation**, shared by the clients paired with its **Agent Daemon**.

**Global Search**

A search across the **Bots**, **Message History**, **Shared Links**, and **Connectors** of the current **Agent Daemon**, including **Bots** in other **Spaces**.

**Shared Link**

A web address shared by the user or a **Bot** in a **Conversation**, together with any link text. The same address shared in two messages has two distinct places in **Message History**.

**Conversation Timeline**

The durable, ordered record of messages, approvals, **Credential Requests**, and **Computer Help Requests** in a **Conversation**. Each item has a stable position assigned by the **Agent Daemon**.

**Computer Help Request**

A **Bot**’s explanation of why a step needs the user’s help, with a choice to take control of the screen or cancel the work. The request and its outcome share one position in the **Conversation Timeline**.

**Conversation Snapshot**

The state returned when a client opens a **Conversation**. It contains the **Bot** profile, the newest page of timeline items, any older unsettled items, active work, any current **Activity Status**, and a cursor for following live events.

**Conversation Sync**

The connection-wide stream for live **Device Notifications** and **Credential Request** status. Each **Conversation** loads its own **Conversation Timeline** when it opens.

**Activity Status**

A short, transient status phrase describing what a **Bot** is currently doing while working in a **Conversation**. It follows the step the **Bot** is taking: thinking, a kind of work such as searching, or the **Bot**'s own short description of the current tool use. It is never stored in the **Conversation Timeline**, stays owned by the active turn (hidden by clients while waiting for user input), and clears once that work finishes.
_Avoid_: tool trace, tool status

**Interim Reply**

A message a **Bot** commits to the **Conversation** partway through a turn before finishing its remaining work. Unlike **Activity Status**, it is durable and stays in the **Conversation Timeline**.
_Avoid_: multi-turn message, progress bubble

**Bot Question**

One or more related questions a **Bot** asks in a **Conversation**, answered together by choosing options or entering short replies. A new text message skips an unanswered **Bot Question**, while answering a separate request leaves it open.
_Avoid_: question card, poll

**Bot Card**

A visual or interactive part of a **Bot** reply that brings together data, controls, or actions in a **Conversation**. A **Bot Card** can be read-only, and responding to one leaves other cards available.
_Avoid_: surface, widget, card

**Pending Bot Card**

A **Bot Card** with at least one open question the **Bot** needs answered to continue its work. When records need separate answers, each required record counts independently. Once those questions close, optional actions can remain available.

**Card Response**

The user's answer to a **Bot Question** or a single decision on a **Bot Card**. A **Bot Question** shows the answer in place. A **Bot Card** shows the decision on the card and as a user entry in the **Conversation Timeline**. Unsubmitted edits stay on the user's device. Any approval required for a subsequent operation remains separate.
_Avoid_: card submission, card reply

**Device Notification**

A system alert on a paired device for a new event that may need the user's attention.

**UserMemory**

The user's explicitly stated facts and standing preferences, shared by all **Bots** on the same **Agent Daemon**. Each fact has one current value. Stating a new value replaces the old one, and the user changes **UserMemory** only in chat.

**Bot Duties**

The standing rules for one **Bot**'s job, such as never deploying on Fridays. The user changes them in chat, one rule at a time.
_Avoid_: Bot memory

**Forgetting**

Ending the use of a fact in **UserMemory** at the user's request. The original messages stay in the **Conversation**, but they cannot bring the fact back. Only the user stating it again can.
_Avoid_: deletion

**Permanent Deletion**

Destroying a **Bot**, its **Conversation** and the memory derived from it. Facts in the shared **UserMemory** remain. Only the user can do this, in the app and after confirming. A **Bot** cannot.
_Avoid_: forgetting

**Observational Memory**

A summary of earlier messages in one **Conversation** that helps its **Agent** maintain continuity.

**Recall**

A **Bot**'s on-demand retrieval of earlier original messages and their sources.

**Desktop Settings**:
The controls for preferences on the current desktop and for configuration shared by **Bots** on its connected **Agent Daemon**.

**Display Language**

The language of Metheus's own text on the current desktop, chosen in **Desktop Settings**. It does not change the language a **Bot** uses in a **Conversation**.
_Avoid_: UI language, app language, locale

**Diagnostics Report**

An English summary of the desktop and its connected **Agent Daemon**, made only from an allowlist of fields that cannot hold secrets, **Conversation** content, paths, or host names. The user copies it or attaches it to a bug report.
_Avoid_: debug info, system info, crash report

**Provider Configuration**

A saved pairing of a model provider and a selected model for an **Agent Daemon**. An **Agent Daemon** can keep configurations for multiple providers.

**Model Token Limits**

The token ceilings for a model offered by a provider. The context window limits the combined input and output, and the output limit caps the generated reply. Providers can offer the same model ID with different limits.

**Daemon Host**

The machine running the **Agent Daemon**. It is available by default as a **Target Device** under the daemon's operating system account, even without a desktop client.

**Target Device**

The **Daemon Host** or a paired remote computer where a **Bot** can perform approved operations. Each computer has one device identity and one execution account. Users can disable device operations while staying connected to chat. “This computer” refers to the sender of that instruction, even when the **Agent Daemon** runs elsewhere.

**Execution Target**

The **Bot Computer** or **Target Device** a **Bot** explicitly addresses for a file or command operation.
_Avoid_: route, destination, location

**Connector**

An integration through which **Bots** on the same **Agent Daemon** use an MCP service. An official **Connector** is provided or endorsed by the service provider.

_Avoid_: MCP App Store, MCP app

**Custom Connector**

A **Connector** created by a user or a **Bot**.

_Avoid_: Custom MCP

**MCP Connection**

A configured way for the **Agent Daemon** to use a **Connector**, optionally authorized for a specific third-party account or workspace.

**MCP Tool Permission**

The permission mode for all tools in one **Connector**, shared across its **MCP Connections**.

**Bot Approval Rule**

A condition that requires a **Bot** to ask the user before performing an otherwise permitted operation. If no rule matches, the **Agent Daemon** lets the operation proceed.

**Authorization Context**

A structured, source-bound grant for one proposed operation. It records the **Conversation** or **Scheduled Task** **Run**, **Bot**, source message or **Bot Card** response, target, allowed operations, allowed resources or paths, credential scope, revision, expiry or revocation, and any explicit user confirmation. A **Bot Card** response can authorize only the scope defined by that card.

**Operation Proposal**

A structured request produced by a **Bot** from its current intent and **Authorization Context**. The **Agent Daemon** validates its target, operation, resource, source, scope, and execution conditions without interpreting the original natural-language intent.

**Credential Vault**

The **Agent Daemon**-level store of user-provided credentials shared across **Bots**, separate from provider, MCP, and Web Search infrastructure keys.

**Vault Credential**

A saved entry in the **Credential Vault** that a **Bot** references by an opaque handle. The **Agent Daemon** controls delivery of selected fields for a particular operation, including a command or browser sign-in on the **Bot Computer**. An application can keep its own signed-in session after delivery.

**Ephemeral Secret**

A temporary, memory-only secret scoped to one originating **Conversation** turn or **Scheduled Task** **Run** (with a 10-minute hard TTL) and discarded afterward without being saved to the **Credential Vault**.

**Credential Request**

A prompt raised during a **Conversation** asking the user to supply a **Vault Credential** or **Ephemeral Secret** (or select an existing **Vault Credential**) without exposing secret values to the model or **Message History**.
