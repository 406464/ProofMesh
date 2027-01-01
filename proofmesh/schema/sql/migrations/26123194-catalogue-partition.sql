-- Listing metadata only. No inference from free text, destructive cleanup or
-- retroactive changes to task status, leases or contribution history.
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS parent_task_id TEXT REFERENCES tasks(task_id)
    CHECK (parent_task_id <> task_id);
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS parent_node_id TEXT
    CHECK (parent_node_id IS NULL OR parent_task_id IS NOT NULL);
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS catalogue_archived BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX IF NOT EXISTS tasks_catalogue_parent ON tasks(parent_task_id)
    WHERE parent_task_id IS NOT NULL;

-- A recovered parent node, when known, must belong to the recorded parent.
CREATE UNIQUE INDEX IF NOT EXISTS nodes_parent_reference ON nodes(task_id,node_id);
ALTER TABLE tasks DROP CONSTRAINT IF EXISTS tasks_parent_node_reference;
ALTER TABLE tasks ADD CONSTRAINT tasks_parent_node_reference
    FOREIGN KEY(parent_task_id,parent_node_id) REFERENCES nodes(task_id,node_id);

-- Keep archived mirrors addressable by ID for audit and outstanding deliveries.
ALTER TABLE pm_projects ADD COLUMN IF NOT EXISTS catalogue_archived BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE pm_work_items ADD COLUMN IF NOT EXISTS catalogue_archived BOOLEAN NOT NULL DEFAULT FALSE;
