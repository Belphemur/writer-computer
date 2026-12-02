# Semantic search with embeddings

Status: **parked** (2026-12-02). Not planned, no ADR.

The maintainer, 2026-12-02: "Wondering what would be the work needed if we wanted to have an embedding model and have multiple choice for it and that would be then its own feature", then: "we won't do it yet, not sure it'll improve the search or other way to find data for the agent directly".

## The open question first

It is not clear that embeddings help more than other ways of getting the agent to the right note. Before any design work, answer:

- **Where does full-text search fail today?** Collect real cases (synonyms, a concept named differently, a question instead of keywords). The CLI's confidence scores (`writer search score`: `score` relative to the best hit and `match` = `text` / `fuzzy` / `filter`) show when the agent is guessing.
- **Would cheaper levers close the gap?** For example:
  - query expansion by the agent (it already rewrites queries);
  - aliases, tags and properties (`writer tag`, `properties`, Bases);
  - the note graph (backlinks, `graph:related`);
  - headings and outlines;
  - a better fuzzy fallback.
- **How to measure.** A small fixed set of questions over a synthetic vault, each with its expected notes. Compare the hit rate in the first 5 results and the agent's tool calls per answer, today against each lever.

Build this only if embeddings clearly win on that set.

## If we build it: shape of the work

It would be a built-in feature (`features/semantic/`, its own kill switch, settings fragment, CLI commands and skill), reached by core search only through a provider point. With it off, search is exactly today's.

1. **Providers behind one interface**, an adapter per provider as with the agent backends:
   - **Local, in process.** An ONNX or candle runtime and a small model (about 30 to 130 MB, e.g. bge-small, nomic-embed). Private and offline, but a large new dependency plus model downloads.
   - **Local, over localhost.** Ollama or LM Studio. No runtime dependency, and it uses what the user already has.
   - **Remote APIs** (OpenAI, Voyage, Mistral). Best quality, but note text leaves the machine: its own opt-in per vault, and the key read from the keychain at use.
2. **Chunking.** Split by heading or paragraph, about 200 to 500 tokens, through the one Markdown scanner (`markdown_mask.rs`) and the file-kind extractors (`index/kinds.rs`), so PDFs, code and drawings come for free.
3. **Storage.** One table in the index: chunk, vector, model id and version. A brute-force scan in Rust handles up to about 100k chunks in tens of milliseconds with no new dependency. Beyond that, `sqlite-vec` or an HNSW index, which is a dependency decision.
4. **Freshness.** The watcher's changed paths feed a background queue, which can be stopped and shows its progress. Changing the model re-embeds everything, with a cost warning for remote providers.
5. **Ranking.** Hybrid: merge the BM25 and vector result lists with reciprocal rank fusion, so the two scores never need a common scale. It reuses `index/rank.rs` and its twin `src/lib/search-rank.ts`, with no second ranker.
6. **CLI and MCP.**
   - `search mode=semantic|hybrid`;
   - `search:similar file=<note>` (related notes);
   - the same `score` / `match` output, with `match: "semantic"`.
7. **Settings.** Provider, model, kinds included, queue status. Terse.
8. **Privacy.** Never log chunk text. Vectors live in app data, not the vault.

## Rough size

- **Phase 1:** a localhost provider, storage, chunking, the update queue, hybrid ranking and the CLI. Medium, about the size of `lint`.
- **Phase 2:** an in-process model. The largest part, mostly packaging, downloads and memory use.
- **Phase 3:** remote providers, and "related notes" in the app's interface.

## Decisions waiting for the maintainer

- Whether to take a new runtime dependency (in-process model), or only localhost providers.
- Whether remote providers are allowed at all.
