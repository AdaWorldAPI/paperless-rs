# paperless-ngx → paperless-rs: transcode plan v1

Status: PLAN, nothing built. Source of record for the method:
ruff `.claude/knowledge/consumer-transcode-furnace-playbook.md` (ore/slag, two
oracles, three-axis mint gate, no hand-rolling, three edits per fact family).
This plan maps paperless-ngx onto that loop and names what exists, what is
missing, and the decisions still open.

Legacy source: `AdaWorldAPI/paperless-ngx` (fork), read at `6ce43be`.

## 1. What the legacy app is made of

| Part | Where | What it carries |
| --- | --- | --- |
| Backend | `src/` Django apps `documents`, `paperless`, `paperless_mail`, `paperless_ai`; one `src/paperless/urls.py` | models (METHOD + STORAGE), DRF views, the REST API |
| Frontend | `src-ui/` Angular; `src-ui/src/app/app-routing.module.ts` | every screen, its route, its guards and its required permission |
| Store | PostgreSQL (Django migrations) | the value oracle |

The frontend router is the screen graph, already as data: 19 component routes
(15 distinct screen components) under one `AppFrameComponent`, 11 redirects,
a `404` route and a `**` fallback. Each
route declares `requiredPermission` (an `action` × `type`),
`requiredPermissionAny`, or `requireAdmin`. That is both the Klickwege and the
RBAC mask, declared, not inferred.

## 2. The two oracles

- **Value parity:** paperless-ngx's PostgreSQL rows, recorded from a running
  instance, against the Rust writes. Needs a paperless-ngx instance with a
  seeded database (open decision D3).
- **Structure parity (Klickwege):** a golden digest of the screen graph —
  routes, redirects, guards, required permission per screen, and the screen
  each `routerLink` opens — harvested, never authored, diffed against the Rust
  render.

## 3. Harvest (ore) — what exists and what is missing

| Stratum | Harvester | State |
| --- | --- | --- |
| Django models, fields, relations | `ruff_python_spo::extract` | exists; run it over `src/` and measure the denominator |
| Code-side navigation (`reverse`, `redirect`, `url_for`) | `ruff_python_spo::navigation` | exists; code-side only, template tags out of scope |
| Django `urlpatterns` and DRF routers | none found yet; `RoutesTo` / `RouteScope` predicates exist | gap: new arm on `ruff_python_spo` (three edits) |
| Angular routes (`Routes` table) | none; ruff has no TypeScript reader, `rails-codegraph`'s frontend-routes stratum reads only CoffeeScript | gap: new arm (sanctioned output #1), closed-vocab scan of the declared route literals |
| Angular `routerLink` click edges | none | gap: same arm, second shape |
| Projection into the Codegraph store | `ruff_codegraph` (`project <config.toml> <out_dir>`) | exists; needs `codegraph/paperless.toml` |
| Class proposals from witnesses | `rails-codegraph::class_proposer` (zammad-rs), copied into op-nexgen `op_codegen_pipeline::class_proposer`; residual proposer `ruff_python_spo::drill::propose` | exists for Rails; the Python side needs the same proposer fed from `ruff_python_spo` facts |

Until an arm exists, its stratum is recorded as slag with a reason and a
remedy (the redmine-rs `codegraph/harvest/slag-klickwege-*.json` shape), so
the gap is counted, not hidden.

## 4. Mint gate (three axes)

A token becomes an OGAR concept only with METHOD ∧ STORAGE ∧ STRUCTURE.
Candidates read off the router's permission types and the Django models:
document, tag, correspondent, document_type, storage_path, custom_field,
saved_view, mail_account, workflow, share_link, user, group, paperless_task,
app_config, ui_settings. The gate decides; this list is only the input.
Already minted in OGAR: `document` (0x080B) and `typed_field` (0x080A), with
`persist_document` / `read_document` / `reconstruct_document` ActionDefs.
Anything else is pulled through `canonical_concept_id`, never copied.

## 5. Render and runtime (what each named crate contributes)

| Concern | Crate | State |
| --- | --- | --- |
| Document IR | `ogar-doc-ir` (OGAR) | used by tesseract-paperless and tesseract-paperless-web |
| Recognition | `tesseract-ogar::OcrExecutor` (tesseract-rs) | used by tesseract-paperless-web |
| Sign-in | `ogar-oidc`, reached through `ogar-auth::federation::AssertionVerifier` | used by tesseract-paperless-web `auth.rs` |
| Session/credentials | `ogar-auth` | used by tesseract-paperless-web and MedCare-rs |
| Authorization | `ogar-rbac` | used only by MedCare-rs today; here it becomes the render's global mask, fed by the harvested `requiredPermission` per screen |
| Screens | askama six-region frame + `a2ui-rs` (`a2ui-server` fieldview, `a2ui-paint` skins) | a2ui-rs has no paperless consumer yet |

Render equation (playbook §6): `live(R) = region_basis[R] ∩ global_mask ∩
local_mask`, with `global_mask = ogar-rbac(role)` over the harvested route
permissions. The nav manifest is editable config seeded from the harvest
(playbook §6b), never a hard-coded route list.

## 5b. Storage: one fast primary, two redundant copies

Requirement (2026-11-30): the lance-graph KV on the Railway volume `volume01`
is for speed, kept as a separate table so file blobs are never in the hot
path; S3 (Tigris) and SharePoint / OneDrive are for redundancy, and the Teams
SharePoint site is the convenient place to use the documents.

| Tier | Holds | Where | Exists today | Gap |
| --- | --- | --- | --- | --- |
| Hot: records | document records, fields, the doc-IR, search keys | lance-graph / Lance table on the Railway volume `volume01` | yes: `tesseract-paperless::store` (`archive.lance`, `ARCHIVE_URI`) | none for the move; the path becomes `volume01` |
| KV: blobs | original bytes, keyed by SHA-256 | a separate Lance dataset on `volume01` (key `FixedSizeBinary(32)`, bytes in a blob-encoded column), never joined into a record scan | partly: originals are plain files, one per SHA-256, in `tesseract_paperless::blobs::BlobStore` (`BLOB_DIR`, `/app/data/blobs` on Railway) | the separate KV table; lance-graph has no blob KV crate, so this lands in the consumer, not as a hand-rolled lance-graph primitive |
| Redundancy: S3 | `originals/<sha256>`, `documents/<sha256>.json`, `metadata/current.json` | Tigris, configured by Railway variables `PAPERLESS_S3_*` | yes: `tesseract-paperless-web` `s3.rs` + `replica.rs` (Slice C), restore runs in `AppState::load` | none; reuse |
| Redundancy + convenience: SharePoint | the same documents, browsable in a Teams SharePoint site / OneDrive | Microsoft Graph upload to the Teams site's document library | the intent shape exists in spear (`UploadIntent`, `DriveScope`); its Graph transport is a stub (report-rs `report-egress-convergence-v1.md`, gap G-D1); `ogar-az` is read-only | spear `transport/graph.rs` resumable upload, then a fan-out stage here |

Rules the tiers keep:

- **Order:** the KV blob lands first, then the record (a record never points
  at bytes that are not there); S3 and SharePoint follow as copies of a
  committed version, never ahead of it. This is the order `replica.rs`
  already uses (original before record; record first on delete).
- **Keys:** one SHA-256 address in all four tiers; no tier invents its own id.
- **Separate configuration:** the S3 client reads only `PAPERLESS_S3_*`, never
  `AWS_*` or report-rs's variables; SharePoint credentials likewise get their
  own variables.
- **SharePoint edits coming back** follow report-rs §12.3: an inbound edit
  becomes a new version whose parent is the version that was pushed, and a
  mismatch with the head is a conflict, not an overwrite.

## 5c. Search: native Tantivy, fed from Lance rows, labels by codebook

paperless-ngx already searches with Tantivy, through `tantivy-py` 0.26
(`src/documents/search/`). Goal (2026-11-30): the same search inside Rust
with no serialization, on lance-graph, keeping label lookup through a
codebook and Tantivy. `crates/paperless-search` is the first slice.

| | paperless-ngx | paperless-search |
| --- | --- | --- |
| Document fed to Tantivy | a Python `tantivy.Document`, each field copied in (title 3×, content 3×) | [`ArrowDoc`]: one row of the record batch Lance returns; every text value is a `&str` into the Arrow buffer. The fork's segment writer indexes any `Document` without converting it |
| Stored fields | every public field `stored=True`: a second copy of all text and label names | none; a hit is read from the `id` fast column, snippets are cut from the text read back from Lance |
| Labels in a document | names (`tag`, `correspondent`, ...) plus bigram twins; a rename reindexes every carrying document | `LabelId` terms; names live once in lance-graph `Codebook`s (≤255 per family, a full kind continues in a new family) |
| Label lookup | through the document fields | exact through the `LabelBook` (codebook), by text through a `LabelIndex` (stemmed words, whitespace chunks, CJK bigrams) built from the label table |
| Analyzers | `paperless_text`, `simple_analyzer`, `simple_search_analyzer`, `bigram_analyzer` | the same chains on the AdaWorldAPI fork; the CJK bigrams are produced over the runs in place instead of over a joined copy (equal to `ngram(2,2)` over `" ".join(runs)`, tested) |
| Autocomplete | words extracted in Python, one value each | the content column indexed again with the same simple → lowercase → ascii_fold chain |
| Permission filter | no owner ∨ owner ∨ viewer ∨ viewer group | the same four clauses |

Not built yet, in order:

1. **Lance wiring.** The document and label tables as Lance datasets on
   `volume01` (`DocIndex::batch_schema()`, `LabelBook::schema()`), read as
   record batches into the index; the codebook's own Lance persistence is a
   named lance-graph gap (`codebook.rs` header) that this table fills on the
   consumer side.
2. **Renaming a label.** `Codebook` has `intern` and no relabel; a rename
   needs `Codebook::relabel(index, name)` in lance-graph-contract.
3. **Query language.** `DocQuery::text` uses Tantivy's parser; paperless-ngx's
   `_query.py` (whoosh-compat syntax, field aliases, date ranges, CJK routing)
   is the next arm.
4. **`notes`, `custom_fields`** (JSON fields) and sorting by label name.
5. **NFC.** paperless-ngx NFC-normalizes text on the way in; here that
   belongs to intake, so Lance holds NFC text and the index reads it as is.

## 6. Phases

1. **Harvest.** Run `ruff_python_spo` over `src/`; write
   `codegraph/paperless.toml`; project with `ruff_codegraph`; record the
   Django-URL and Angular strata as slag. Output: ore ndjson + slag counts.
2. **Arms.** Angular route + `routerLink` arm, Django `urlpatterns`/DRF arm:
   each is vocab → arm → digest section, with a neutral fixture in ruff.
3. **Klickwege digest.** Golden structure oracle in this repo.
   (2026-12-04: the frontend half is read by the AdaWorldAPI codegraph fork
   instead of a new ruff arm: `codegraph/harvest/klickwege-paperless.json`,
   gap in `docs/KLICKWEGE-GAP.md`. Still unread: route permissions,
   redirects, Django URLs.)
4. **Mint.** Run the class proposer; gate each candidate on three axes
   (5+3 council for ambiguous ones); mint in `ogar-vocab`.
5. **Render.** askama frame + a2ui-rs over the minted ClassViews, RBAC mask
   from the harvested permissions, OIDC sign-in, OCR via `tesseract-ogar`.
6. **Parity.** Structure: render → parse → re-derive against the digest.
   Value: PostgreSQL rows against the Rust writes.

## 7. Decisions

Decided 2026-11-30:

- **D1:** paperless-rs is the transcode consumer; intake and OCR come from
  tesseract-rs by git; tesseract-paperless-web keeps running until parity.
- **D2:** the Angular arm uses a full TypeScript parser and walks the AST
  (handles computed routes), not a literal scan.
- **D3:** structure oracle and harvest first; the value oracle is deferred.

The options as they were put:

- **D1 — where the consumer lives.** This repo's CLAUDE.md marks its crates a
  dead copy and points at tesseract-rs's `tesseract-paperless-web`, which runs
  in production and already composes doc-ir, OIDC, auth and OCR. Options:
  (a) paperless-rs becomes the transcode consumer (like
  openproject-nexgen-rs) and tesseract-paperless-web runs until parity;
  (b) the transcode lands inside tesseract-paperless-web. Recommended: (a),
  with intake and OCR consumed from tesseract-rs by git, not copied.
- **D2 — the Angular arm's home.** A TypeScript reader is new to ruff.
  Recommended: a closed-vocabulary scan of declared route literals (the same
  discipline as the ERB arm), not a full TS parser.
- **D3 — the value oracle.** Needs a paperless-ngx instance with PostgreSQL
  and a seeded corpus to record rows from.
