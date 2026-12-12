# Bot Card accessibility checks

Run `bun test tests/a2ui tests/conversation-sync.test.ts` from `apps/metheus`. The mixed-catalog replay fixture checks an explicit name, bound description, live region and hidden state. The Conversation Sync examples exercise the registered A2UI custom elements, including per-row names, native labels, tab navigation, a hidden decorative icon, image text, local and server errors, correction without focus loss, and the client’s retention and retry text.

## Native check for #385

A temporary macOS harness loaded a local production bundle of `BotCard` and the app stylesheet in an isolated, nonpersistent `WKWebView`. It used the `batch form` and `templated item action` examples. The form added a tab panel, chip choices, a badge, a dependent priority check and long unbroken labels. The harness sent key events directly to that web view and captured submissions locally.

- With keyboard navigation enabled, Left and Right moved tab focus and Space selected the focused tab. Tab moved through the active panel, note, checkbox, filter, choice group, slider, native date segments and actions. Computed styles showed a focus outline or ring, including on the panel and date input. The date segments needed `:focus-within` in WebKit.
- Arrow keys and Space changed a chip selection. Changing priority from 3 to 2 showed the notification check, and returning to 3 cleared it without moving focus. Up changed the selected date segment. Return on the action produced one submission.
- Typing separate notes in two list rows and pressing Return on the second action submitted item index 1 with only the second note.
- At 200, 240, 320 and 480 CSS pixels the content’s scroll width matched its container. Before the wrapping changes the 240-pixel case extended to 759 pixels.

## Native check for #389

A second temporary macOS harness used a local production build and the app stylesheet in an offscreen, nonactivating `WKWebView` with a nonpersistent data store. It rendered `bot-card-surface.json` and `independent forms` together through Conversation Sync in one snapshot. The form added explicit names and descriptions on the name field and its action. The response handler captured requests locally. Network connections were disabled in the page.

- The updated badge showed `Ready` with the name `Build status`, bound description `Atlas` and `aria-live="polite"`. The `Save project name` action referenced the retention warning, visible `Save name` text and added help through `aria-describedby`.
- After input events changed the name to `Orion` and the description to `private draft`, the description action referenced its minimum-length error. With keyboard navigation enabled, Tab from the name field focused `Save project name` with `:focus-visible`. Return sent one `rename` action. Its values contained only `name` set to `Orion`. The description was still present. Key events went directly to the web view.
- With the error visible and again with both draft discard controls present, the container's scroll width equaled its client width at 200, 240, 320 and 480 CSS pixels.

## Manual VoiceOver check for #385 and #389

Speech and announcement order are pending human verification. Use a visible macOS client with an isolated test profile and scripted responses. Keep the production Conversation and provider disconnected. Use an existing VoiceOver test environment. Record the macOS and client versions, Display Language, VoiceOver verbosity and the order of the phrases actually heard. Use English for the following examples.

1. Replay `apps/agent-daemon/tests/fixtures/bot-card-surface.json` in message order. Pause after the first three messages, focus the preceding text, then apply the final status update. Listen for the polite `Ready` update after the current speech. Verify that focus stays put and the badge is identified as `Build status` with description `Atlas`. In the `comparison tabs` scenario from the same Conversation Sync test, verify that Control–Option–Right skips the hidden status icon.
2. Replay the `accessible form` scenario from `apps/metheus/tests/conversation-sync.test.ts`. It uses `batch form` in `apps/agent-daemon/tests/fixtures/bot-cards.json` with the explicit labels, descriptions and dependent date check added by the scenario. Use the same local response capture as the fixture. Navigate to `Order note`, clear it and pause. Check for an invalid field announcement and `Enter a note.` without a focus jump. Tab to `Delivery date` and listen for its formatted value, help and `Add a note for delivery.`
3. Focus `Confirm order` without activating it. Check that its role, visible `Confirm all` text, help, validation feedback and the warning that answers go to the Bot and stay in the Conversation are available before submission. Record missing, repeated, interrupted or out-of-order speech, including whether a live error interrupts the warning.
4. Return to `Order note` and type `Restored`. Verify that focus stays in the field. Revisit the date and action and verify that stale errors are no longer spoken and that the retention notice is still available. Confirm the capture recorded no submission. Repeat with keyboard Tab and VoiceOver navigation separately.

## Limits

These observations cover WebKit layout, keyboard events and DOM accessibility attributes. The isolated window in #385 exposed a remote WebKit accessibility element without a readable subtree. VoiceOver speech, announcement order, the full Tauri timeline and other platform web views remain unverified. In a native client, check that the explicit name, visible action text and retention notice are available on the action, that a correction clears the associated error, and that concealed decorative content is skipped.