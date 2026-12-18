// Regenerate with UPDATE_DAEMON_API=1 cargo test --locked -p metheus-agent-daemon daemon_api
import type { ConversationSnapshot } from "../../src/lib/generated/daemonApi.ts";

export const conversationSnapshot = {
  "bot": {
    "id": "00000000-0000-0000-0000-000000000001",
    "name": "Fixture",
    "duties": null,
    "allowAutonomousTaskCreation": false
  },
  "items": [
    {
      "position": "9223372036854775805",
      "settled": false,
      "kind": "message",
      "message": {
        "id": 4,
        "role": "assistant",
        "text": "One question",
        "attachments": [
          {
            "id": "00000000-0000-0000-0000-000000000003",
            "name": "notes.txt",
            "mediaType": "text/plain",
            "available": true
          }
        ],
        "citations": [
          {
            "afterUtf16": 12,
            "botId": "00000000-0000-0000-0000-000000000001",
            "documentId": "00000000-0000-0000-0000-000000000009",
            "documentRevision": 2,
            "title": "notes.txt",
            "locator": {
              "chunkIndex": 0,
              "sectionPath": "Tone",
              "pageNumber": null,
              "slideNumber": null,
              "sheet": null,
              "rowStart": null,
              "rowEnd": null,
              "cellRange": null
            }
          }
        ],
        "cards": [
          {
            "kind": "question",
            "id": "00000000-0000-0000-0000-000000000002",
            "blocking": true,
            "question": {
              "id": "tone",
              "prompt": "Which tone?",
              "kind": "single",
              "required": true,
              "options": [
                {
                  "id": "formal",
                  "label": "Formal"
                }
              ]
            }
          }
        ]
      },
      "work": {
        "messageId": 4,
        "status": "queued"
      },
      "cardStates": [
        {
          "cardId": "00000000-0000-0000-0000-000000000002",
          "outcome": "pending"
        }
      ]
    },
    {
      "position": "9223372036854775806",
      "settled": false,
      "kind": "credential_request",
      "credentialRequest": {
        "id": "00000000-0000-0000-0000-000000000005",
        "bot": "00000000-0000-0000-0000-000000000001",
        "status": "pending",
        "kind": "custom",
        "persistence": "vault",
        "label": "Account",
        "reason": "Sign in",
        "suggestedName": "Account credential",
        "allowedHosts": [
          "example.com"
        ],
        "fields": [
          {
            "name": "token",
            "label": "Token",
            "secret": true
          }
        ]
      }
    }
  ],
  "hasEarlier": true,
  "unsettled": [],
  "work": [
    {
      "messageId": 4,
      "status": "queued"
    }
  ],
  "provisional": [
    {
      "turnId": "00000000-0000-0000-0000-000000000006",
      "segment": 2,
      "text": "Draft reply"
    }
  ],
  "activityStatus": {
    "turnId": "00000000-0000-0000-0000-000000000006",
    "text": "Reviewing the draft",
    "kind": "reading"
  },
  "chatWait": {
    "oldestMessageId": 4,
    "latestMessageId": 4,
    "messageCount": 1,
    "pendingSinceMs": 1730000000000,
    "rootTurnId": "00000000-0000-0000-0000-000000000006",
    "rootBlockers": [
      {
        "kind": "credential_request",
        "requestId": "00000000-0000-0000-0000-000000000005"
      }
    ]
  },
  "nativeDesktopConsentPending": false,
  "cursor": "9223372036854775807"
} satisfies ConversationSnapshot;
