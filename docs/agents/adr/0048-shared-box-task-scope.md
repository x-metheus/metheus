# Keep one shared Bot Computer and isolate task cleanup with Guest Task Scope

B3 keeps one persistent Bot Computer shared by all Bots on an Agent Daemon because shared software, command-line state and a stable computer match the product model. Since BoxLite execution APIs cannot prove cleanup for one execution's descendants, every ordinary task is handled by a formal Guest Task Scope inside the shared Box, while the Daemon uses whole-Box stop only after all Bot activity has ended.

## Considered Options

- **One Box per Bot** reduces the failure boundary, but changes the product promise that Bots share one Linux environment and still does not provide task-level cleanup when a Bot has multiple activities.
- **One Box per task** gives each task a Box-level cleanup boundary, but breaks persistent browser and software state and turns the Bot Computer into an ephemeral execution environment.
- **Keep one shared Box without a Task Scope** preserves the environment, but cannot distinguish one task's descendants from another Bot's work and cannot satisfy the cleanup contract.
- **Stop the shared Box after every task** is unsafe because it also terminates other Bots, screens, takeovers and explicitly managed services.

## Consequences

Guest Task Scope owns the task-level process contract, cleanup receipt and regression fixture. The Daemon owns the shared Box activity ledger, wake gate, idle timer and whole-Box stop. A missing or inconclusive cleanup receipt produces `cleanup_unconfirmed` and `OutcomeUnknown`, blocks idle shutdown, and forbids automatic replay, retargeting or authorization expansion. The shared Box remains a trust boundary rather than a system-level isolation boundary between Bots. The Guest Task Scope contract must define its guarantee for ordinary descendants and record processes outside that guarantee.
