# Record Computer Help Requests in the Conversation Timeline

This extends [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md). A user returning to a Conversation needs to find an outstanding decision and see whether another client has already acted. Store the **Computer Help Request** as one `computer_help` item with a stable position, a reason and a status. Update that item as the user takes control, hands back or cancels.

The request alone grants no authority and leaves the viewer closed. The Agent Daemon checks the live request and screen before accepting a decision. After restart it marks outstanding requests stale and recovers interrupted work separately. Tool execution traces, frames and input stay out of the Conversation Timeline.
