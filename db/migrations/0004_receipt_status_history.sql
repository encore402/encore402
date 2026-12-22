ALTER TABLE receipts
    ADD COLUMN status_history JSONB NOT NULL DEFAULT '[]'::jsonb;
