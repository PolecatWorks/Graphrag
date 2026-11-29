DROP INDEX IF EXISTS idx_graph_tuples_epistemic;
DROP INDEX IF EXISTS idx_knowledge_objects_epistemic;

ALTER TABLE graph_tuples
    DROP COLUMN IF EXISTS properties,
    DROP COLUMN IF EXISTS verified_by,
    DROP COLUMN IF EXISTS confidence,
    DROP COLUMN IF EXISTS epistemic_status;

ALTER TABLE knowledge_objects
    DROP COLUMN IF EXISTS properties,
    DROP COLUMN IF EXISTS verified_by,
    DROP COLUMN IF EXISTS confidence,
    DROP COLUMN IF EXISTS epistemic_status;
