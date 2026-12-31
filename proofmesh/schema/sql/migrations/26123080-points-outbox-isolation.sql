-- A parked lease has no confirmed decision. Keep it in the pending order
-- index: its task must not spend the remaining budget ahead of this event.
ALTER TABLE points_claim_outbox
    ADD COLUMN parked_at TIMESTAMPTZ,
    ADD CONSTRAINT points_parked_unacknowledged
        CHECK (parked_at IS NULL OR delivered_at IS NULL);

CREATE INDEX points_claim_outbox_parked ON points_claim_outbox (parked_at, event_id)
    WHERE parked_at IS NOT NULL;
