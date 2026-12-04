# paperless-ngx, read from its source

These files say what the harvest read from paperless-ngx and what it could
not read yet. Everything under `harvest/` is written by
`crates/paperless-harvest`, except `klickwege-paperless.json`, which is read by the codegraph fork; `slag-map.conf` is the one hand-edited input. The plan is `docs/PAPERLESS-NGX-TRANSCODE-PLAN.md`.

| File | What it holds |
| --- | --- |
| `harvest/receipt-paperless.json` | The source revision and what each `ruff_python_spo` extractor delivered: models, fields, functions, and the plain extractor's residuals per reason |
| `harvest/slag-klickwege-paperless.json` | Every source stratum no harvester reads yet, each with its source file, reason and remedy: the work queue |
| `harvest/slag-map-paperless.json` | Every plain-extractor residual, grouped and ranked: `melt` names the ruff arm or setting that would turn the group into fields or edges, `inert` says why it stays slag, `triage` means no rule covers it yet |
| `harvest/klickwege-paperless.json` | The structure oracle: every Angular screen with its component and layout, and every navigation edge, read by the AdaWorldAPI codegraph fork; regeneration and the gap it shows are in `docs/KLICKWEGE-GAP.md` |
| `slag-map.conf` | The rules behind the slag map, as data (hand-edited; first match wins) |
| `harvest/ore-*.ndjson` | The SPO ore. Regenerable and several MB, so not committed |

## Regenerate

With a paperless-ngx checkout:

```bash
cargo run -p paperless-harvest -- /path/to/paperless-ngx codegraph/harvest "$(git -C /path/to/paperless-ngx rev-parse HEAD)"
```
