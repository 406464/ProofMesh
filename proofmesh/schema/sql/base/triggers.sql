-- All business side-effect triggers have been migrated to explicit Rust transactions
-- (migrations 0019-0021). Tamper-proof audit triggers remain in migration 0012,
-- and opt-in disabled outbox triggers remain in migrations 0008-0009.
DO $$ BEGIN END $$;
