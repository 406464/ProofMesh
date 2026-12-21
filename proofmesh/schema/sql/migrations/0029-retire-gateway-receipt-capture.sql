-- #1017. Apply in the cutover window after stopping the legacy gateway.
-- 0009 attached receipt capture to shared runtime_settings. Keep the settings,
-- historical outbox rows, replay indexes and score ledger for reconciliation.
-- Qualify both objects so an already-retired tenant cannot drop a public function.
DO $retire$
BEGIN
    EXECUTE pg_catalog.format(
        'DROP TRIGGER IF EXISTS capture_gateway_receipt ON %I.runtime_settings',
        current_schema()
    );
    EXECUTE pg_catalog.format(
        'DROP FUNCTION IF EXISTS %I.capture_gateway_receipt()',
        current_schema()
    );
END;
$retire$;
