# Bot Card accessibility checks

Run `bun test tests/a2ui tests/conversation-sync.test.ts` from `apps/metheus`. The mixed-catalog replay fixture checks an explicit name, bound description, live region and hidden state. The Conversation Sync examples exercise the registered A2UI custom elements, including per-row names, native labels, tab navigation, a hidden decorative icon, image text, local and server errors, correction without focus loss, and the client’s retention and retry text.

## Native check for #385

A temporary macOS harness loaded a local production bundle of `BotCard` and the app stylesheet in an isolated, nonpersistent `WKWebView`. It used the `batch form` and `templated item action` examples. The form added a tab panel, chip choices, a badge, a dependent priority check and long unbroken labels. The harness sent key events directly to that web view and captured submissions locally.

- With keyboard navigation enabled, Left and Right moved tab focus and Space selected the focused tab. Tab moved through the active panel, note, checkbox, filter, choice group, slider, native date segments and actions. Computed styles showed a focus outline or ring, including on the panel and date input. The date segments needed `:focus-within` in WebKit.
- Arrow keys and Space changed a chip selection. Changing priority from 3 to 2 showed the notification check, and returning to 3 cleared it without moving focus. Up changed the selected date segment. Return on the action produced one submission.
- Typing separate notes in two list rows and pressing Return on the second action submitted item index 1 with only the second note.
- At 200, 240, 320 and 480 CSS pixels the content’s scroll width matched its container. Before the wrapping changes the 240-pixel case extended to 759 pixels.

The isolated window exposed a remote WebKit accessibility element without a readable subtree. VoiceOver speech, announcement order, the full Tauri timeline and other platform web views remain unverified. In a native client, check that the explicit name, visible action text and retention notice are available on the action, that a correction clears the associated error, and that concealed decorative content is skipped.