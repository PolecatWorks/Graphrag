# Spec 29: Local Dev Port Alignment (`graphrag` `:8081` HTTP, `:8091` HaMS)

**Status:** `complete`  
**Derived From:** Canonical `PolecatWorks/Mfe-shell` `spec/architecture/local-dev-port-registry.md`  
**Last Updated:** 2026-12-24  

## Objective

Align `Graphrag` local dev ports with the canonical PolecatWorks port registry (`:8081` HTTP, `:8091` HaMS) so `make gr-be-watch` and `make gr-be-dev` run in parallel with `agent-as-data` (`:8080`), `Angry-agent` (`:8082`), and `data-engine` (`:8083`) without port collisions, while preserving container/Helm internal defaults (`:8080`/`:8079`).

## Changes

1. **`graphrag-container/config.yaml`**:
   - Set `server_port: 8081` and `hams.address: "127.0.0.1:8091"`.
   - Leaves `charts/graphrag/configs/config.yaml` unchanged (`0.0.0.0:8080` / `0.0.0.0:8079`).
2. **`Makefile`**:
   - Update `BACKEND_PORT ?= 8081` and `BACKEND_HEALTH_PORT ?= 8091`.
   - Pass `GRAPHRAG_BE__SERVER_PORT=$(BACKEND_PORT)` and `GRAPHRAG_BE__HAMS__ADDRESS="127.0.0.1:$(BACKEND_HEALTH_PORT)"` in `gr-be-dev` and `gr-be-watch` so CLI overrides take effect.
3. **`integration-tests/run-tests-local.sh`**:
   - Update default `LOCAL_BE_URL` to `http://localhost:8081` and `LOCAL_HAMS_BE_URL` to `http://localhost:8091`.

## Test & Verification Strategy

- Run `make test` (`gr-be-test`) to confirm all Rust unit and config tests pass.
- Confirm `charts/graphrag/configs/config.yaml` remains unchanged (`8080`/`8079`).
