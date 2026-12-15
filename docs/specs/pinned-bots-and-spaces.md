# Spec: Pinned Bots, Spaces and the Bot context menu

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0029](../agents/adr/0029-minimum-protocol-version.md) · [ADR 0039](../agents/adr/0039-separate-avatar-definitions-from-agent-state.md)

Baseline: `43279f26` on `main`, which includes the sidebar previews and status marks from #549. Revised after independent reviews of the spec and the ticket plan by codex/gpt-6.3-astra.

## Problem Statement

The sidebar lists every **Bot** in one column sorted by name. As the number of **Bots** grows, the ones I talk to every day sit wherever the alphabet puts them, and **Bots** for unrelated parts of my life are mixed together. I cannot change the order. Deleting or renaming a **Bot** means opening it first and finding the control in its drawer.

## Solution

- **Pinned Bots.** I can pin any number of **Bots**. They appear as a grid of larger avatars fixed at the top of the sidebar, whichever **Space** I am looking at.
- **Spaces.** I can divide the other **Bots** into named **Spaces** and look at one at a time, switching with dots at the bottom of the sidebar, a horizontal swipe or a shortcut. A **Space** only organizes the list. It isolates nothing.
- **My order.** I can drag **Bots** into any order, into and out of the pinned area, and onto another **Space**.
- **Context menu.** Right-clicking a **Bot** offers Pin, Move to, Mark as unread, Rename and Delete.
- **Shortcuts.** ⌘1 to ⌘9 open the first nine visible **Bots**. Holding ⌘ shows each number.

Pins, **Spaces** and order belong to the **Agent Daemon**, so every paired desktop shows the same arrangement. Read state stays on each desktop, as it does today.

## User Stories

### Pinned Bots

1. As a **Bot** user, I want to pin a **Bot** so that it stays at the top of the sidebar.
2. As a **Bot** user, I want **Pinned Bots** shown as larger avatars with their names, so that I recognize them at a glance.
3. As a **Bot** user, I want **Pinned Bots** to stay visible while I scroll the list or switch **Spaces**.
4. As a **Bot** user, I want more than two rows of **Pinned Bots** to scroll within their own area, so that pins never push the list out of view.
5. As a **Bot** user, I want a **Pinned Bot** to appear only in the pinned area, and to return to its **Space** and position when I unpin it from the menu.
6. As a **Bot** user, I want a **Pinned Bot** to show the same unread, waiting and failure marks as any other **Bot**.

### Spaces

7. As a **Bot** user, I want to create a **Space** by giving it a name, from the "+" menu or while moving a **Bot**.
8. As a **Bot** user, I want to see only the **Bots** in the current **Space**, plus my **Pinned Bots**.
9. As a **Bot** user with no **Spaces** of my own, I want the sidebar to look as it does today, without dots.
10. As a **Bot** user, I want to switch **Spaces** by clicking a dot, swiping sideways over the sidebar, or pressing ⌥⌘← or ⌥⌘→.
11. As a **Bot** user, I want to see a **Space**'s name when I point at its dot.
12. As a **Bot** user, I want switching **Spaces** to leave the open **Conversation** alone, so that browsing never interrupts what I am reading.
13. As a **Bot** user, I want a dot to show when a **Bot** in that **Space** needs me or has an unread message.
14. As a **Bot** user, I want a notification that opens a **Bot** to switch to the **Space** that holds it.
15. As a **Bot** user, I want to rename or delete a **Space** from its dot's context menu.
16. As a **Bot** user, I want deleting a **Space** to move its **Bots** to Home and never delete them.
17. As a **Bot** user, I want a new **Bot** placed at the end of the **Space** I am looking at.
18. As a **Bot** user, I want each desktop to remember its own current **Space**.

### Order and dragging

19. As a **Bot** user, I want to drag **Bots** to reorder the pinned area and the current **Space**.
20. As a **Bot** user, I want to drag a **Bot** into the pinned area to pin it, and out of it to unpin it.
21. As a **Bot** user, I want to drag a **Bot** onto a **Space**'s dot to move it there, with the dot growing and showing its name so that I can confirm the target before letting go.
22. As a **Bot** user, I want my existing **Bots** to keep their current order after the update.

### Context menu and shortcuts

23. As a **Bot** user, I want to right-click a **Bot** without opening its **Conversation**.
24. As a **Bot** user, I want to rename a **Bot** in place in the sidebar.
25. As a **Bot** user, I want to mark a **Bot** as unread after reading its message, so that I remember to come back to it, and mark it as read without opening it.
26. As a **Bot** user, I want Delete last in the menu, in the destructive color, with the existing confirmation.
27. As a **Bot** user, I want ⌘1 to ⌘9 to open **Bots** in the order I see them, **Pinned Bots** first, so that a pinned **Bot** keeps its number in every **Space**.
28. As a **Bot** user, I want to hold ⌘ and see each **Bot**'s number, in both the expanded and the collapsed sidebar.

### Collapsed sidebar and several devices

29. As a **Bot** user, I want the collapsed sidebar to show **Pinned Bots**, a divider, the current **Space**'s **Bots**, and the dots stacked vertically.
30. As a **Bot** user with two desktops, I want pins, moves, renames, new **Bots** and deletions on one to appear on the other.
31. As a **Bot** user connected to an older **Agent Daemon**, I want to be told that pins and **Spaces** need an update instead of seeing them fail.

## Implementation Decisions

### Delivery order

```text
1 ─┐
   ├─→ 3 ─→ 4 ─┬─→ 5
2 ─┘           ├─→ 6
               └─→ 7
```

| Ticket | Blocked by | Owns |
|---|---|---|
| 1. Rename, delete and mark **Bots** from a context menu | none | Bot list module, context menu, name dialog, sidebar test setup |
| 2. Show **Bots** created or deleted on another desktop | none | `bot_list_changed`, protocol 17 |
| 3. Pin **Bots** to the top of the sidebar | 1, 2 | Placement request and its pin part, stored **Bot** order, support check, shared status mark |
| 4. Organize **Bots** into **Spaces** | 3 | Listing and creating **Spaces**, the **Space** part of placement, visible **Bot** order, switching **Spaces** and opening a **Bot** |
| 5. Manage **Spaces** and see where attention is needed | 4 | Renaming and deleting **Spaces**, dot menu and marks, notification navigation |
| 6. Drag **Bots** to reorder, pin and move them | 4 | Drag dependency, mapping from a drop to a request |
| 7. Switch **Bots** and **Spaces** by shortcut and swipe | 4 | Shortcuts, number hints, swipe |

Tickets 1 and 2 can run in parallel, and so can 5, 6 and 7. Merge 6 last of those three, because its drag wrappers go around what 5 and 7 add. Everything merges into the integration branch, which reaches `main` once. The protocol version rises once, in ticket 2.

Ticket 1 starts by moving the Bot list out of the workspace component, so that later tickets extend one place. Tickets 4 and 5 each add their own **Space** requests to the desktop's native proxy allowlist, which rejects any request path it does not list, and to that allowlist's tests.

### Daemon (tickets 2 to 5)

- **Stored state.** A **Space** has an id and a name, ordered by creation. A **Bot** gains an optional **Space** (none means Home), a position within that **Space**, and an optional pin position. Home has no row.
- **Migration.** Two additive migrations. Ticket 3 adds the order of all **Bots** and the pin position: existing **Bots** start unpinned, numbered in today's order, which is case-insensitive name, then id. Ticket 4 adds **Spaces** and membership: every **Bot** starts in Home, and the order and pins from ticket 3 stay as they are.
- **New and renamed Bots.** A new **Bot** goes to the end of its list. Renaming a **Bot** no longer moves it.
- **Positions are whole numbers** rewritten for the affected list inside the same transaction. The lists are short, so fractional keys and an ordering library are unnecessary.
- **Placing a Bot.** The existing **Bot** update request gains two independent optional parts. One unpins the **Bot** or pins it before a given **Bot** or at the end. The other places it in a **Space** or Home, before a given **Bot** or at the end. An omitted part is unchanged, so pinning keeps the **Bot**'s **Space** and position. Unpinning and moving Home are explicit values, distinct from leaving the part out. One edit can carry both parts and applies both or neither. An unknown **Space** is an error. Ticket 3 settles this shape and implements the pin part. Ticket 4 adds the **Space** part.
- **Pin request (protocol 17).** `PATCH /bots/{id}` accepts `{"pin":{"kind":"pin"}}` to append, `{"pin":{"kind":"pin","before":"<Bot UUID>"}}` to insert before a pin, or `{"pin":{"kind":"unpin"}}` to unpin. Omitting `pin` preserves pin status and order. A **Pinned Bot** has `"pinned": true` in its profile.
- **Order includes hidden Bots.** A **Space**'s order covers its **Pinned Bots**, although the list does not show them. A placement removes only the moved **Bot** and inserts it directly before the named neighbor in that full order. Without a neighbor, or when the neighbor has left the list, it goes to the end. Every other **Bot** keeps its relative order.
- **Creating a Bot** accepts an optional **Space**, Home when absent, and appends to it.
- **Spaces** have list and create requests (ticket 4), and rename and delete requests (ticket 5). Names are trimmed and must not be empty, the rule **Bot** names follow. Duplicate names are allowed. Deleting a **Space** appends its **Bots**, pinned ones included, to Home in their current order, in the same transaction. Pins are unaffected.
- **List order.** The **Bot** list returns **Pinned Bots** by pin position, then the rest by **Space** (Home first, then creation order) and position. Each **Bot** carries its **Space** and whether it is pinned. The response leaves out the **Space** for Home and the pin for an unpinned **Bot**, so existing fixtures and older daemons need no special case. Numeric positions stay private. The desktop derives each visible list by filtering this one.
- **Sync.** Placement uses the existing **Bot** profile event, which already makes paired desktops refetch the list. Creating or deleting a **Bot**, and creating, renaming or deleting a **Space**, have no such event today: a second desktop can keep showing a deleted **Bot**. Ticket 2 extends the store's existing deletion counter to count creation too, and sends one new `bot_list_changed` frame on the workspace stream after each commit. Tickets 4 and 5 add **Space** changes to the same counter. The desktop refetches **Bots**, and **Spaces** once they exist, on that frame and after every catch-up, whether or not it asked for previews. Several changes may arrive as one frame. When two desktops reorder at once, the later write wins.

### Protocol compatibility (ADR 0029)

- The change is additive. Ticket 2 raises `PROTOCOL_VERSION` to 17 and leaves both minimums unchanged.
- *New daemon, older desktop.* The desktop ignores the new fields and the unknown frame, and shows **Bots** in the order received. Its create and edit requests work unchanged.
- *New desktop, older daemon.* One support check, added in ticket 3, compares the `/health` protocol version with 17, like the avatar check. Below 17 the sidebar shows the plain list. Pin, Move to and New Space are disabled with the existing prompt to update the **Agent Daemon**, and dragging is off. The desktop sends no **Space** request and no placement field: an older daemon rejects an edit with unknown fields and silently ignores them on creation. Rename, Delete and creation keep working.

### Pinned area (ticket 3)

- A grid with a 60 px avatar and a one-line name per **Bot**, above the scrolling list. It has no message preview. Columns follow the sidebar width: three at the default 16rem. The area is absent when nothing is pinned.
- It grows to two rows, then scrolls internally.
- The status mark sits at the avatar's lower right, as in the collapsed sidebar today. Rows and pinned avatars share one mark.
- Collapsed, **Pinned Bots** form a single column at the usual 48 px, separated from the list by a divider. The whole column scrolls together.

### Context menu (ticket 1, Pin in ticket 3, Move to in ticket 4)

- Items in order, each with an icon: Pin or Unpin; Move to ▸; Mark as read or Mark as unread; a separator; Rename Bot; a separator; Delete, destructive.
- Move to lists Home and every **Space**, checks the **Bot**'s own, then a separator and New Space…. Moving appends to the target **Space**. It never changes the pin or the **Space** on screen.
- Mark as read shows when the **Bot** has an unread message, otherwise Mark as unread. Both change only the local read position the previews already keep, so the choice stays on this desktop and needs no daemon change.
  - Mark as unread moves the read position to just before the latest message. It is disabled when that message is not from the **Bot**, or when the **Agent Daemon** sends no preview.
  - Opening a **Bot** marks it as read, as today. Marking the open **Bot** as unread exempts that **Bot** and message position from automatic reading. Status updates at the same position, dialogs, window focus and switching **Spaces** keep the mark. It clears when the user opens another **Bot** and returns, chooses Mark as read, or a newer message arrives while the **Conversation** is visible.
  - Mark as read clears the unread mark only. Marks for credentials, approvals, answers and failures stay until the user acts on them.
- Rename Bot appears only for unpinned **Bots** in the expanded sidebar. The collapsed sidebar omits the item and its separator. Names can still be changed in the drawer.
- Opening the menu does not select the **Bot**. The menu also opens from the keyboard's standard context-menu gesture on a focused **Bot** or dot. Closing it returns focus to that item, or to a neighbor when the item is gone. Delete uses the existing confirmation. The drawer keeps its own Delete.
- In the expanded sidebar, Rename edits the name in the row. Enter saves. Escape, leaving the editor, folding the sidebar or switching **Spaces** cancels an unsubmitted edit without opening a dialog. A save already submitted continues. If it fails while collapsed, the workspace shows the error and expanding the sidebar allows an inline retry. Only creating and renaming **Spaces** use the name dialog. The drawer keeps its existing save-on-blur behavior.
- Add the menu from the project's component library, next to the existing dropdown menu.

### Space switcher (ticket 4; dot marks, dot menu and notification navigation in ticket 5)

- Dots sit in the sidebar footer, Home first. With only Home, the footer looks as it does today. Otherwise Settings becomes an icon beside the dots. Collapsed, the dots stack vertically above "+" and Settings.
- The current dot is filled. Pointing at or focusing a dot shows the **Space** name. No **Space** title appears in the list. When the dots do not fit, their row scrolls and keeps the current one in view. The collapsed stack has a bounded height, so that "+", Settings and the list stay reachable.
- A dot carries a mark for the **Bots** in that **Space** that are not pinned: the attention color when any is waiting on a credential, approval or answer or has failed, otherwise the unread color when any is unread. Work in progress alone shows nothing. The mark reads the state the rows already use.
- A dot's context menu has New Space…, Rename… and Delete. Home's has only New Space…. Deleting a **Space** that holds **Bots** asks for confirmation and says they move to Home.
- "+" opens a menu with New Bot and New Space… in both the expanded and the collapsed sidebar. The existing provider guard applies to New Bot only, here and in an empty **Space**, because organizing **Bots** needs no provider. Existing tests that expect a disabled "+" test the menu item from ticket 4 on. Creating a **Space** from "+" or from a dot's menu switches to it. Creating one from Move to moves the **Bot** and stays put.
- An empty **Space** shows a short hint and a New Bot button.
- The current **Space** is a local preference per **Agent Daemon**, stored like the selected **Bot**. A saved **Space** that no longer exists falls back to Home.
- Switching **Spaces** never changes the open **Conversation**. A notification or link that opens a **Bot** today also switches to its **Space**, unless the **Bot** is pinned. If the list does not have the **Bot** yet, the switch waits for the refetch. This happens once per navigation: the current **Space** is never derived from the open **Bot**, so browsing stays independent. When nothing is selected, for example after deleting the open **Bot**, the desktop opens the first visible **Bot**, otherwise the first in the list.

### Dragging (ticket 6)

- Use `@dnd-kit`, which T3 Code, Orca and Paseo use for their sidebars. Its pointer events avoid the native drag interception in Tauri webviews. Only the primary button drags, after a short movement threshold, and never from a name being edited. Finishing a drag does not open the **Bot**.
- The drop target decides the result:

| From | To | Result |
|---|---|---|
| Pinned area | Pinned area | Reorder pins |
| Current **Space** | Current **Space** | Reorder the **Space** |
| Current **Space** | Pinned area | Pin at that position, keep the **Space** |
| Pinned area | Current **Space** | Unpin, place in the current **Space** at that position |
| Either | A dot | Unpin if pinned, append to that **Space** |

- A drop that leaves the **Bot** where it is sends no request. The desktop compares what the user sees, so a hidden **Pinned Bot** between two neighbors does not count as a move.
- While a **Bot** is over a dot, the dot grows, its hit area widens and the **Space** name appears. Dropping does not switch **Spaces**, and neither does hovering.
- With nothing pinned, a drop area labeled for pinning appears at the top during a drag.
- The collapsed sidebar supports the same drags.
- The drag preview stays separate from the fetched list, which can refresh during a drag. A drop is applied at once to the latest list, by **Bot** and neighbor. If the request fails, the desktop discards that change, refetches and shows the problem. It never restores an earlier copy of the list, which could bring back a **Bot** deleted elsewhere. If the dragged **Bot** disappears, the drag is cancelled.

### Shortcuts and swipe (ticket 7)

- ⌘1 to ⌘9 open the Nth visible **Bot**: pins first, then the current **Space**. Windows and Linux use Ctrl. Match the physical digit row so that layouts with shifted digits work.
- Holding the modifier alone for a moment shows the numbers, so ordinary shortcuts such as ⌘C do not flash them. Expanded rows show the number at the right in place of the status mark. Pinned and collapsed avatars show it at the upper right and keep the status mark. Releasing the key or leaving the window hides them.
- ⌥⌘← and ⌥⌘→ go to the previous and next **Space**, as in Arc. Windows and Linux use Ctrl+Alt with the arrows. Some Linux desktops reserve that combination. Clicking and swiping still work there.
- Shortcuts work from the message composer. They are inactive while a dialog or menu is open, during text composition, and while the user controls a **Bot Screen** that has focus. The sidebar sheet on narrow windows does not count as a dialog. Opening a **Bot** closes it, as a click does.
- A horizontal swipe over the list or the pinned area moves one **Space**. Over the dots, it scrolls their row. One gesture moves at most one **Space**, however long its momentum lasts. It does not wrap at the ends. Only the list slides. Motion follows the existing Full, Reduced and Off setting.

### Text

Add Pin, **Pinned Bot**, **Space** and Home to the translation glossary and all four catalogs. Ticket 3 adds the pin terms and ticket 4 the rest. Suggested terms: Pin is 固定, 釘選 and ピン留め. **Space** is 空间, 空間 and スペース. Home is 主页, 首頁 and ホーム.

## Testing Decisions

Test what the user or a paired desktop can observe, at seams that already exist. Child tickets carry behavior-level acceptance criteria and keep existing checks passing. The scenarios below run once all children land.

- **Daemon over HTTP** (the agent-daemon `conversation` integration harness, beside the rename and deletion cases):
  - pin, move, reorder and unpin, then restart and read the same order;
  - a missing neighbor appends, and an unknown **Space** is rejected;
  - one edit that unpins and moves applies both parts, or neither when the **Space** is unknown;
  - moving one **Bot** keeps the relative order of the others, hidden **Pinned Bots** included, and unpinning returns a **Bot** to its place;
  - deleting a **Space** keeps its **Bots**, pinned ones included, in order at the end of Home;
  - a second paired client, with or without previews, receives the profile event after a placement and `bot_list_changed` after a **Bot** is created or deleted and after each **Space** change;
  - create and edit requests from an older desktop still work.
- **Native proxy** (its existing allowlist tests): the **Space** requests pass, and unlisted methods and paths are still denied.
- **Migration** (the existing schema upgrade tests): a database from the current release keeps its **Bots** in name order, all in Home and unpinned. One that already has pins and an order keeps both when **Spaces** are added.
- **Desktop** (the onboarding harness that drives the `bot-previews` and `bot-avatars` scenarios):
  - the menu pins, moves, renames and deletes another **Bot** without changing the open **Conversation**;
  - deleting the open **Bot** opens the first visible one, with an empty current **Space**, with no **Bots** left, and when a notification selects another **Bot** meanwhile;
  - Mark as unread on a **Bot** that is not open survives a restart. On the open **Bot** it survives a status update at the same position and a dialog, and clears when the user returns from another **Bot** or a newer message arrives. Mark as read leaves an approval mark in place;
  - a **Pinned Bot** appears once and has no Rename;
  - **Space** switching, the local preference, its fallback to Home, and a notification that reveals another **Space**, including one for a **Bot** not yet in the list;
  - without a provider, New Space works and New Bot stays guarded;
  - a failed drop after a refetch keeps the refetched list;
  - dot marks follow credential, approval, input, failure and unread state;
  - number shortcuts and hints follow the visible order;
  - new scenarios run at protocol 17 with the production minimum, which ticket 1 sets up. A separate one at 16 shows disabled actions and the update prompt, and sends no **Space** request or placement field. The harness's current older-daemon scenario predates that minimum and stays as the avatar case.
- **Drop results.** The DOM emulator has no layout, so test the mapping from drag source and target to the update request as a plain function covering every row of the table above and a drop that changes nothing, including one beside a hidden **Pinned Bot**.
- **Real app, before merge** (`mise run dev`): drag in both sidebar widths, including onto dots and with auto-scroll; right-click, click and drag on the same row, with the drawer open; trackpad swipe momentum; more than two rows of pins; more dots than fit; a narrow window; the shortcuts on macOS, Windows and Linux; light, dark and reduced motion.

## Out of Scope

- New window, Copy conversation ID and Hide from sidebar in the menu.
- Sharing read state between paired desktops.
- **Space** icons, colors and reordering.
- Dragging or hovering to switch **Spaces**, and dragging a dot.
- Reordering **Bots** by keyboard. Pinning and moving are available from the menu.
- Customizable shortcuts.
- Giving a **Space** its own memory, credentials, files or provider settings.
- Letting **Bots** read or change pins and **Spaces**.
- Searching the sidebar.

## Further Notes

- Zen Browser is the reference for dots that stack vertically when the sidebar collapses. Grok Bot is the reference for the pinned grid, the context menu and the number hints.
- Collapsible groups in one list were considered, as in T3 Code and Orca. The user preferred **Spaces** for their look. The stored data, one optional group per **Bot**, would serve either presentation.
