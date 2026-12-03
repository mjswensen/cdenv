---
id: 92
created: 2026-12-03
depends-on: []
---

# Apply live HTTPS origin allow to the running container helper configuration

Remaining work under the issue-68 contract, found while implementing issue 86. Audited against source `4ec9f84` on 2026-12-03.

The container's managed Git credential helper configuration is written only when the credential bridge starts (`crates/cdenv-agent/src/credential_bridge.rs`, `ManagedGitCredentialIntegration::refresh` before `HelloAck`). A later `credentials allow` or `enable --host` reconciles the host supervisor policy, but nothing rewrites the container configuration. An origin that was not granted when the bridge started therefore stays on the container's own helpers until the next `up` or restart.

This conflicts with issue 68 ("Policy changes apply to subsequent requests from already integrated clients") and with `docs/operations.md`, which says enable/allow/deny/disable reconcile without restarting anything.

Deny is not affected for security: a live-denied origin keeps its managed helper section until restart, and the host broker refuses its lookups. After restart its section is removed and native container helpers apply again.

## Done when

- A live `allow`/`enable --host` for a new origin installs the managed helper for that origin in the running generation without rerunning lifecycle hooks, restarting the container, or tearing down unrelated services. Existing processes pick it up on their next Git invocation.
- Decide and document whether a live deny also removes the origin's managed section immediately (restoring native helpers) or keeps it until restart while the host refuses lookups. Either way, a denied origin never reaches host helpers.
- Updates go through the authenticated host-to-bridge path; the container cannot request a configuration change. Preserve the byte-for-byte preservation of existing container configuration and the owned-fragment rules from issue 68.
- Extend the packaged revocation workflow (or a sibling test) with a live allow of a previously ungranted origin, observed from an already running SSH session.
- Fix the operations doc if behavior differs from its current wording.
