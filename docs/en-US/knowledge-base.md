# Knowledge Base

[中文](../zh-CN/knowledge-base.md)

The knowledge base turns local security notes, playbooks, vulnerability guides, and organizational standards into retrievable context for Agents.

## Enable

```yaml
knowledge:
  enabled: true
  base_path: knowledge_base
  embedding:
    provider: openai
    model: text-embedding-v4
    base_url: https://dashscope.aliyuncs.com/compatible-mode/v1
    api_key: sk-...
```

When `embedding.base_url` is set, indexing and queries call an OpenAI-compatible `/embeddings` endpoint with Bearer authentication. When it is empty (or provider is `local`), the server uses deterministic local feature vectors for offline operation and tests; semantic quality is lower than a remote embedding model. Knowledge and application data share the same SQLite database.

## Internal Pipeline

```mermaid
flowchart LR
    F["Markdown / Web item"] --> M["Manager"]
    M --> C["Chunker"]
    C --> E["Embedding"]
    E --> V["SQLite Vector Index"]
    Q["Agent query"] --> MQ["MultiQuery"]
    MQ --> V
    V --> R["Rerank"]
    R --> P["Post-process"]
    P --> A["Agent context"]
```

Quality depends on source structure, chunk size, embedding quality, and rerank behavior.

## Content Writing

Bad:

```text
SQL injection is dangerous. Use sqlmap. Filter input.
```

Better:

```markdown
# MySQL UNION Injection Verification

## Preconditions
- Parameter is concatenated into SELECT.

## Steps
1. Use `order by` to infer column count.
2. Use `union select null,...` to find reflection.
3. Use read-only functions to confirm DB type.

## False Positives
- WAF error page.
- Generic error page.

## Fix
- Parameterized queries.
- Least DB privilege.
```

Structured headings and concrete steps improve chunking and retrieval.

## Tuning

Use a fixed test query set, then change one variable at a time:

- empty results: lower `similarity_threshold`, verify indexing;
- wrong topic: improve titles and category/risk type;
- broken context: tune `chunk_size` and `chunk_overlap`;
- noisy results: raise threshold or fix rerank;
- high cost: lower `multi_query.max_queries`, `prefetch_top_k`, or `top_k`.

## MCP Tools

Enabled KB registers tools such as:

- list risk types;
- search knowledge base.

Prompt roles to query the KB before giving vulnerability validation or remediation advice when unsure.

## Retrieval Logs

Use logs to improve content:

- frequent no-results queries: missing content or synonyms;
- low scores: titles/terms mismatch;
- duplicate hits: merge or categorize docs;
- Agent ignores results: output may be too long or not actionable.

## Source Anchors

- Knowledge indexing and retrieval: `rust/crates/csai-server/src/knowledge.rs`
- Persistence: `rust/crates/csai-server/src/db.rs`
- HTTP routes: `rust/crates/csai-server/src/server.rs`
- Runtime tools: `rust/crates/csai-server/src/runtime_tools.rs`
