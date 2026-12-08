-- Work keeps its attempt identity across process restarts. A queued continuation
-- has one Inbox delivery even when several inputs shared the interrupted Turn.
ALTER TABLE conversation_work ADD COLUMN turn_id BLOB;
ALTER TABLE conversation_work ADD COLUMN retry_leader INTEGER;
CREATE INDEX conversation_work_by_turn ON conversation_work(turn_id);
CREATE INDEX conversation_work_by_retry_leader ON conversation_work(retry_leader) WHERE retry_leader IS NOT NULL;

-- Preserve ownership when a reservation finishes concurrently with continuation startup.
ALTER TABLE external_effect_guards ADD COLUMN receipt_turn_id BLOB;
CREATE INDEX external_effect_guards_by_receipt_turn ON external_effect_guards(bot_id, receipt_turn_id);
ALTER TABLE completed_effect_receipts ADD COLUMN requires_confirmation INTEGER NOT NULL DEFAULT 0
    CHECK (requires_confirmation IN (0, 1));
