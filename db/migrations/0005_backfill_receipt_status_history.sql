-- Backfill receipts.status_history for rows created before migration 0004
-- (which added the column with DEFAULT '[]'::jsonb). Initial status is always
-- 'pending_settle'; final statuses are reconstructed from the current status
-- and the row timestamps.
UPDATE receipts
SET status_history = CASE status
    WHEN 'pending_settle' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at)
        )
    WHEN 'paid' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'paid_pending_execution', 'at', updated_at),
            jsonb_build_object('status', 'paid', 'at', updated_at)
        )
    WHEN 'paid_pending_execution' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'paid_pending_execution', 'at', updated_at)
        )
    WHEN 'paid_upstream_failed' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'paid_pending_execution', 'at', updated_at),
            jsonb_build_object('status', 'paid_upstream_failed', 'at', updated_at)
        )
    WHEN 'unknown_do_not_repay' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'unknown_do_not_repay', 'at', updated_at)
        )
    WHEN 'escalated' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'escalated', 'at', updated_at)
        )
    WHEN 'expired' THEN
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', 'expired', 'at', updated_at)
        )
    ELSE
        jsonb_build_array(
            jsonb_build_object('status', 'pending_settle', 'at', created_at),
            jsonb_build_object('status', status, 'at', updated_at)
        )
END
WHERE status_history = '[]'::jsonb;
