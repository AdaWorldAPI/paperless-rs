# paperless-ngx, read from its source

These files say what the harvest read from paperless-ngx and what it could
not read yet. Nothing here is written by hand: `crates/paperless-harvest`
writes them. The plan is `docs/PAPERLESS-NGX-TRANSCODE-PLAN.md`.

| File | What it holds |
| --- | --- |
| `harvest/receipt-paperless.json` | The source revision and what each `ruff_python_spo` extractor delivered: models, fields, functions, and the plain extractor's residuals per reason |
| `harvest/slag-klickwege-paperless.json` | Every source stratum no harvester reads yet, each with its source file, reason and remedy: the work queue |
| `harvest/ore-*.ndjson` | The SPO ore. Regenerable and several MB, so not committed |

## Regenerate

With a paperless-ngx checkout:

```bash
cargo run -p paperless-harvest -- /path/to/paperless-ngx codegraph/harvest "$(git -C /path/to/paperless-ngx rev-parse HEAD)"
```
