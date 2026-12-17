-- Delivery retries, snooze reminders and Web Push.
ALTER TABLE webhook_delivery ADD COLUMN payload TEXT;
ALTER TABLE webhook_delivery ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE webhook_delivery ADD COLUMN next_retry_at TEXT;
CREATE INDEX IF NOT EXISTS webhook_delivery_retry_idx ON webhook_delivery(status, next_retry_at);
ALTER TABLE notification ADD COLUMN snooze_notified_at TEXT;
