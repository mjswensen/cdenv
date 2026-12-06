---
id: 93
created: 2026-12-05
depends-on: []
---

# Diagnose intermittent supervisor exit before readiness during SSH-agent confirmation recovery

Found while getting CI green for issue 86. Observed at source `0bcbf3f` on 2026-12-06.

`packaged_ssh_agent_simulated_confirmation_allow_reject_timeout_recovery_and_client_isolation` failed once in eight executions: the release (non-coverage) run on the x86_64/pinned leg of [CI run 47601054501](https://github.com/mjswensen/cdenv/actions/runs/47601054501). The other seven executions passed, and the test passed on every leg in the runs before and after.

It failed at `workflow.recover`, the `cdenv up` that follows the bounded confirmation timeout (`tests/integration/tests/credentials.rs`, around line 1832):

```
credential bridge recovery failed
stderr: cdenv: environment failed: environment reconciliation failed: cannot prepare forwarding supervisor runtime: detached supervisor exited before authenticated readiness (exit status: 1)
```

That message comes from `wait_for_supervisor` (`crates/cdenv-cli/src/forwarding.rs`). The new supervisor exited with status 1 before it answered an authenticated status request. Its stderr goes to `/dev/null` on purpose, so the log has no reason.

Possible lead: `1a4e6de` (issue 86) fixed a bug where any control client that disconnected before its reply stopped the supervisor. This failure happened before that fix, so it may be related, for example a recovery that races an old supervisor's exit. That is unconfirmed.

## Done when

- Either the root cause is identified and fixed with a regression test, or enough later CI runs pass to rule out a recurrence after `1a4e6de`, with that conclusion recorded here.
- If more diagnostics are needed, the supervisor reports why it exited before readiness through a channel that cannot leak the manifest, grants, or private host context. For example, a bounded, redacted exit reason in the private runtime directory that `wait_for_supervisor` can surface.
- `cdenv up` never reports success while no ready supervisor serves the generation.
