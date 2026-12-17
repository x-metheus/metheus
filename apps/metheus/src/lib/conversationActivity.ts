import type { AvatarFrame, AvatarState } from "@metheus/avatar";
import { itemWork, workNeedsProvider, type AgentWork, type ChatWait, type ConversationFrame, type ConversationItem } from "./agentDaemon.ts";
import type { ConversationFeed } from "./conversationSession.ts";

function active(work: AgentWork) {
  return work.status === "queued" || work.status === "running" || work.status === "waiting";
}

function failed(work: AgentWork) {
  return work.status === "interrupted" || work.status === "failed";
}

/** One continuous stream. Observe accepted items before React can batch several deliveries into one render. */
export class ConversationActivity {
  private readonly pending = new Set<number>();
  private replaying = true;
  get caughtUp() { return !this.replaying; }
  // Only the first placements awaiting this stream's next React commit.
  readonly arrivals = new Set<string | number>();
  private eligible = false;
  private supersededError: ConversationFeed["error"];
  private failed: boolean;
  cue: AvatarFrame["cue"];

  constructor(private readonly feed: ConversationFeed, public chatWait: ChatWait | null = null) {
    // A snapshot can restore a pose but cannot establish how the batch began.
    let latest: AgentWork | undefined;
    for (const item of feed.work.values()) {
      if (active(item)) this.pending.add(item.messageId);
      if (!latest || item.messageId > latest.messageId) latest = item;
    }
    this.failed = !!latest && failed(latest);
  }

  recordArrival(id: string | number) {
    if (this.caughtUp) this.arrivals.add(id);
  }

  observe(frame: ConversationFrame): string | undefined {
    if (frame.event === "caught_up" && frame.id === undefined) this.replaying = false;
    if (frame.event === "chat_wait" && frame.id === undefined) this.chatWait = frame.data;
    if (frame.event === "error") {
      this.cue = undefined;
      this.eligible = false;
    }
    if (frame.event !== "item" || frame.id === undefined) return;
    const item = frame.data as ConversationItem;
    // Help cancellation also publishes settled and completed. Neither carries the help ID.
    if (item.kind === "computer_help" && (item.help.status === "cancelled" || item.help.status === "stale")) {
      this.cue = undefined;
      this.eligible = false;
    }
    if (item.kind !== "message") return;
    if (item.work && item.work.messageId !== item.message.id) {
      this.eligible = false;
      return;
    }
    let completed = false;
    for (const work of itemWork(item)) {
      if (this.observeWork(work)) completed = true;
    }
    if (completed && !this.pending.size && this.eligible && item.settled) return frame.id;
  }

  private observeWork(work: AgentWork) {
    if (active(work)) {
      this.cue = undefined;
      // A legacy stream without a replay boundary can still show poses and controls.
      if (!this.pending.size) this.eligible = this.caughtUp;
      // A retry can supersede the notice while another message keeps the failed batch open.
      if (!this.pending.has(work.messageId)) {
        this.failed = false;
        this.supersededError = this.feed.error;
      }
      this.pending.add(work.messageId);
      return;
    }
    const observed = this.pending.delete(work.messageId);
    if (work.status !== "completed") {
      this.eligible = false;
      if (observed && failed(work)) this.failed = true;
      return;
    }
    return observed;
  }

  pose(attention: boolean, providerMissing = false): AvatarState {
    const { work, error } = this.feed;
    let running = false, waiting = false, queued = false, missing = false, unknown = false;
    for (const item of work.values()) {
      switch (item.status) {
        case "running": running = true; break;
        case "waiting": waiting = true; break;
        case "queued":
          if (providerMissing || workNeedsProvider(item)) missing = true;
          else queued = true;
          break;
        case "completed": case "interrupted": case "failed": break;
        default: unknown = true;
      }
    }
    if (unknown && !running && !waiting && !queued && !missing) return "unknown";
    if (attention) return "attention";
    if (running) {
      const kind = this.feed.activityStatus?.kind;
      switch (kind) {
        case "thinking": case "searching": case "reading": case "writing": return kind;
        case "running_command": case "using_computer": return "executing";
        default: return "working";
      }
    }
    if (waiting) return "waiting";
    if (queued) return "queued";
    if (missing || this.failed || (error && error !== this.supersededError)) return "blocked";
    return "idle";
  }
}
