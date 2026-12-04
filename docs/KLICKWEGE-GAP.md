# Klickwege gap: paperless-ngx screens against the running archive

> **Measured** 2026-12-04. paperless-ngx at `fc2c32d` read by the
> AdaWorldAPI codegraph fork at `f72c9d2`
> (`codegraph/harvest/klickwege-paperless.json`: 22 screens, 58 transitions).
> The archive side is `tesseract-rs/crates/tesseract-paperless-web` at
> `46006e9`, read from its router (`src/routes.rs`) and templates.

## Why codegraph and not a new ruff arm

Plan phase 2 called for an Angular arm (D2: a full TypeScript parser) for
the Routes table and the `routerLink` edges. The codegraph fork already does
both: its Angular router framework turns each `Routes` entry into a `route`
node with its component and layout, and its template synthesizer turns
`routerLink`, `router.navigate` and event bindings into `navigates` edges.
On paperless-ngx it indexes 918 files in about 12 s. So the two frontend
strata of `slag-klickwege-paperless.json` are read; what it does not read is
listed under `unread` in the new file:

- the guard data (`requiredPermission`, `requiredPermissionAny`,
  `requireAdmin`), which the RBAC mask needs;
- the `redirectTo` entries;
- the Django side (`src/paperless/urls.py`, DRF router): no route nodes.

The ruff Angular arm therefore shrinks to the guard data and the redirects,
or becomes a codegraph synthesizer. The Django URL arm is unchanged.

## Screens

| paperless-ngx screen | component | archive | status |
|---|---|---|---|
| `/dashboard` | DashboardComponent | `/dashboard` | present |
| `/documents` | DocumentListComponent | `/documents` (search, filters by correspondent, type and tag, sort) | present; no bulk edit |
| `/view/:id` | DocumentListComponent | `/views/:id`, saved from `/views` | present |
| `/documents/:id` | DocumentDetailComponent | `/documents/:hash` with preview, original, archive PDF, details, notes, assign, suggestions, review | present |
| `/documents/:id/:section` | DocumentDetailComponent | one page, no section tabs | partial |
| `/asn/:id` | DocumentAsnComponent | `/asn/:n` | present |
| `/attributes`, `/attributes/:section` | DocumentAttributesComponent | `/definitions` (correspondents, document types, tags; rules; retire) | partial: no storage paths, no custom fields |
| `/trash` | TrashComponent | `/trash` (restore, delete, empty) | present |
| `/tasks` | TasksComponent | none; ingest is synchronous | absent |
| `/savedviews` | SavedViewsComponent | views are saved and deleted, no management page | partial |
| `/share-links` | ShareLinksComponent | none | absent |
| `/workflows` | WorkflowsComponent | none | absent |
| `/mail` | MailComponent | none | absent |
| `/ocr-templates` | OcrTemplatesComponent | none | absent |
| `/usersgroups` | UsersAndGroupsComponent | OIDC sign-in and customer scopes; no user or group management | absent |
| `/settings`, `/settings/:section` | SettingsComponent | `/lang` only | absent |
| `/config` | ConfigComponent | none | absent |
| `/logs` | LogsComponent | none | absent |
| `/` , `/404` | redirect, NotFound | `/` is the upload form | n/a |

Of the 19 screens that carry function, 8 are present, 4 partial and 7 absent.
Every absent one is a management or admin screen; the document workflow
(dashboard, inbox, list, detail, trash, ASN) is covered.

## Transitions worth checking

From the 58 `navigates` edges, the workflow ones and their archive state:

| transition (paperless-ngx) | archive |
|---|---|
| `DocumentDetailComponent.nextDoc` / `previousDoc` | present (neighbours in archive order) |
| `DocumentDetailComponent.saveEditNext` | present as "Mark reviewed, next" from the inbox |
| `DocumentDetailComponent.close` → `/documents`, `/view/:id`, `/dashboard` | back link to the list or inbox |
| `TasksComponent.openDuplicateDocument` → `/documents/:id/:section` | upload of a duplicate lands on the existing document |
| `BulkEditorComponent.manageShareLinkBundles` → `/share-links` | absent with bulk edit and share links |
| `TaskNotificationService.show` → `/tasks` | absent with tasks |

## Next slices, by what they buy a user

1. **Bulk edit** on `/documents`: select, then assign or remove a
   correspondent, type or tag, or delete. The data and `MetaStore::assign`
   exist; only the selection and one batch route are missing
   (`PAPERLESS-NGX-PARITY.md` §5 "Multi-select → batch metadata").
2. **Tasks**: an upload queue with state (queued, processing, failed,
   duplicate), so a multi-page upload is not a blocking request.
3. **Storage paths and custom fields** on the attributes screen.
4. Admin screens (mail, workflows, OCR templates, share links, users and
   groups, settings, config, logs): each needs its own store first.

## Regenerate

```bash
# copy src/ and src-ui/ of a paperless-ngx checkout to a scratch directory,
# so the checkout itself gets no .codegraph/ directory
CODEGRAPH_TELEMETRY=0 node <codegraph>/dist/bin/codegraph.js init <scratch>
```

Then read `<scratch>/.codegraph/codegraph.db`: `route` nodes with their
`references` edges (component; `layout: true` for the frame), and every
`navigates` edge with its source's file and qualified name.
