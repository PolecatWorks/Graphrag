-- Add HNSW cosine similarity index for pgvector semantic search
CREATE INDEX IF NOT EXISTS idx_knowledge_objects_embedding_hnsw
    ON knowledge_objects
    USING hnsw (embedding vector_cosine_ops);
