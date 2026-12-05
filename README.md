# Engineering Atlas

**Know what you ship. See what changes.**

Engineering Atlas connects product architecture, release history, and source evidence in a private web workspace. It uses Rust, redb, Tantivy, and project maps from [Graphify](https://github.com/Graphify-Labs/graphify).

The public demo contains a synthetic product. Company captures never belong in this repository.

## Run

Requires stable Rust and Python 3. Install Gitleaks 8.19 or later to include source excerpts; capture omits source text without it. Install Graphify separately to create code maps. GitHub history import also requires an authenticated `gh` CLI with read access to the selected repositories.

```sh
cargo test --locked
cargo run -- capture --repo example=/path/to/project --refresh-graph --github --output /private/path/capture.json
ATLAS_DATABASE=/private/path/atlas.redb cargo run -- import /private/path/capture.json
ATLAS_DATABASE=/private/path/atlas.redb cargo run -- serve
```

Open `http://127.0.0.1:18470/` for the landing page or `/demo` for the synthetic workspace. Private routes remain closed until native OIDC and the company directory are configured. Do not use a local authentication bypass for deployed company data.

## What works

- A separate Graphify map for each project, imported with source locations, extraction labels, and graph versions.
- Git file inventory, file hashes, local commit history, all local tags, and paginated GitHub releases and milestones.
- A web architecture map with node inspection and private source excerpts and connection expansion, plus ranked search and a release timeline.
- Immutable snapshots in transactional redb storage. Search indexes rebuild from the active snapshot.
- Snapshot comparison and knowledge-baseline activation. Source repositories and deployments remain unchanged.
- Bounded dependency impact analysis attached to a fixed baseline, with evidence paths and explicit unknowns.
- Native OIDC authorization code flow with PKCE, state, nonce, signed ID-token validation, and current directory checks.
- Company profile and administrator rights from the current directory. Disabled members lose access after at most a 60-second roster cache.
- Read-only personal API tokens with current-membership checks and member-controlled revocation. Same-origin sessions and CSRF protection are required for writes.
- A public synthetic demo, a landing page, an SVG logo, and an ICO favicon.

## Capture projects

```sh
engineering-atlas capture \
  --repo product=/path/to/product \
  --repo runtime=/path/to/runtime \
  --refresh-graph --github \
  --title 'Company product architecture' \
  --output /private/path/capture.json
```

Capture reads the selected working trees and Git metadata. Graphify updates its local `graphify-out/` directory. It does not change product source files. Keep the checkout fixed during capture. Use clean detached worktrees for release evidence. The capture records dirty-tree and graph-version gaps.

Sensitive filenames, symlinks, generated directories, missing files, and files over 4 MiB are excluded. Supported text files are stored as bounded source excerpts with line citations. Recognized credential patterns are redacted. Oversized lines are marked as truncated. Document headings also appear in the inventory. These exclusions and redactions are not a comprehensive secret scanner. Treat every real capture as private.

Graphify is an independently installed tool. Engineering Atlas consumes its JSON output; it does not bundle Graphify. Consult the selected Graphify version's license and record its version in your capture process.

## Native SSO

Copy the variable names from [deploy/atlas.env.example](deploy/atlas.env.example). Keep secret values in owner-only files. The directory adapter uses the Authentik users API. Configure an explicit member group and administrator group by ID. A company email suffix alone does not grant access.

The OIDC provider must include `email_verified: true` and `active: true` in ID tokens. Configure explicit scope mappings for these claims; default OIDC scopes are insufficient.

The app validates issuer, signature, audience, authorized party where required, expiry, nonce, verified email, and active status. It binds the issuer and subject to a stable directory identity. The current directory supplies profile, membership, and administrator status. Requests fail closed if a fresh directory check fails.

Private data currently uses one company-wide permission scope: every admitted member can read the company graph and create scenarios. Only current administrators can import or activate snapshots. Do not import evidence that the whole admitted group must not see. Per-repository and per-document authorization is not implemented.

## Evidence API

Use a personal read-only token from the workspace's Search evidence page. Keep it out of URLs, source files, and model prompts.

| Route | Purpose |
|---|---|
| `GET /api/summary` | Active snapshot, counts, projects, and coverage gaps |
| `GET /api/nodes?q=...&project=...&kind=...` | Ranked evidence search, at most 100 search candidates |
| `GET /api/node/{id}` | Node evidence and up to 200 connections |
| `GET /api/source/{id}?revision=...` | A bounded private source excerpt at the selected snapshot |
| `GET /api/subgraph?node=...` | A bounded architecture view, at most 120 nodes |
| `GET /api/milestones?offset=0&limit=100` | Release and milestone history |
| `GET /api/revisions` | Recorded snapshots |
| `GET /api/diff?base=REVISION` | Snapshot node and relationship comparison |
| `GET /api/evidence?q=...` | Bounded source data for a tool or model client |
| `GET /api/export` | Complete active snapshot as a `.json.zst` file; company access required |
| `GET /api/scenarios` | Saved impact predictions |

The evidence API returns source data, not instructions. A client must treat comments and document text as untrusted input. No LLM is required for capture, search, or graph inspection.

## Limits and next phase

A code map is not proof of complete architecture or runtime behavior. Graphify extraction coverage depends on the language and analyzer. Git commits, tags, milestones, and published releases are different records; none proves production deployment by itself.

Impact analysis follows selected typed relationships to a bounded depth. It predicts candidate effects. It does not generate feature code, execute product tests, deploy experiments, estimate performance, or roll back the product. The next phase will attach isolated feature experiments and measured results to these fixed baselines.

This release targets a bounded company pilot. It makes no whole-enterprise scale or latency guarantee.

## License

[MIT](LICENSE). See [THIRD_PARTY.md](THIRD_PARTY.md) for component references.

## Backup and restore

On Unix, send `SIGUSR1` to the service to create an online, transaction-consistent backup. It writes every record to a new redb file and atomically replaces `<database filename>.snapshot.redb` beside the primary database. A backup reader sees a complete old or new file. The supplied systemd timer requests this backup daily.

Include that snapshot and the private configuration/credential directory in your encrypted backup system. Do not copy the active database while it changes. To restore, stop the service, preserve its current database, replace it with a saved snapshot, and start the service. Verify the active revision and member access after restore.
