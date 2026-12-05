# Architecture

The Rust service owns a transactional redb store, a rebuildable in-memory Tantivy index, native OIDC sessions, and a static web interface.

A capture produces schema version 1. Nodes have stable IDs, a kind, plane, basis, source revision, locator, content digest, and analyzer. Edges retain their own evidence. Gaps are explicit records.

The private capture process reads project Git state, refreshes each Graphify map, and imports the map's code elements and relationships. GitHub releases and milestones use paginated read-only API calls. The service stores immutable snapshots identified by a SHA-256 digest. A published active dataset contains one matching graph, search index, and revision.

The interface shows scoped graph views rather than a whole-company graph at once. A node inspector exposes its evidence and connections. The release view keeps tags, milestones, and deployments distinct. Search results lead to the same inspector.

Scenario records reference a fixed snapshot. Dependent-to-dependency edges propagate possible effects in reverse; output edges propagate forward. Containment does not imply impact. Each effect retains an edge path. Analysis stops at depth eight or 5,000 effects and reports truncation.

The first release has a single company-wide access scope. Active members can read the graph. Administrator status is checked against a directory cache that expires after 60 seconds. A failed refresh refuses access. Public routes contain only the landing page and a bundled synthetic example.

Feature execution belongs to a later isolated runner. It must use a separate identity, an explicit product revision, recorded tests, and a rollback plan. The web service must not execute arbitrary commands from graph text or model output.
