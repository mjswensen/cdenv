# Socktainer compatibility assessment

Status: investigation closed without enabling support

Assessment date: 2026-11-17

Related issue: 67

## Decision

cdenv does not currently claim compatibility with Socktainer and must not
automatically discover or select it.

Socktainer is a promising Docker-compatible endpoint for Apple's `container`
runtime, but the available source and release evidence is not enough to show
that it preserves the `cdenv-devcontainer-v1` contract. In particular,
Socktainer targets Docker Engine API 1.51 while cdenv's verified Bollard adapter
requires API 1.55. Archive upload and several Docker option semantics also have
known differences from Docker Engine.

A future investigation should begin with explicit endpoint selection:

```sh
DOCKER_HOST="unix://$HOME/.socktainer/container.sock" cdenv doctor
```

Automatic discovery, fallback, or persisted runtime selection should be
considered only after a pinned conformance run passes.

## Evidence reviewed

This assessment is a source and release review. It is not the result of a
macOS hardware conformance run.

The upstream reference was Socktainer v1.6.1, released 2026-11-09:

- Release: <https://github.com/socktainer/socktainer/releases/tag/v1.6.1>
- Release binary SHA-256:
  `de658af26c007c9e3bd49c2bbdd0ea04da45efdb29f32b8c1016f5845525e475`
- Upstream compatibility target: Docker Engine API 1.51
- Upstream API matrix:
  <https://socktainer.github.io/docs/api-feature-parity>

No Socktainer binary was installed or executed for this assessment. Therefore
no versions are recorded for the test host, macOS, Apple silicon hardware,
Apple `container`, Docker CLI, or Docker Compose. No cdenv workflow is marked
as passing.

## Existing cdenv endpoint behavior

cdenv already supports an explicitly selected local Unix socket without
runtime-specific adapter code:

- `DockerEndpoint` accepts an absolute `unix://` `DOCKER_HOST`.
- A configured socket that is absent or not a Unix socket fails without
  fallback.
- The resolved endpoint is injected into Docker CLI and Compose subprocesses.
- Bollard is constructed against the same socket path.
- A non-default `DOCKER_CONTEXT` is rejected.

These properties provide the correct starting point for a future test:
explicit `DOCKER_HOST` remains authoritative and a stale Socktainer socket
cannot silently select Docker Desktop or another daemon.

Socktainer's socket is not in cdenv's automatic discovery list. It should
remain absent until compatibility and state migration behavior are established.

Relevant implementation:

- `crates/cdenv-cli/src/docker.rs`
- `crates/cdenv-cli/src/docker_cli.rs`
- `crates/cdenv-cli/src/bollard.rs`

## Compatibility gaps and risks

### Version and API negotiation

cdenv currently verifies these minimums:

- Docker CLI 29.7.1
- Docker Engine 29.6.2
- Docker Engine API 1.55
- Docker Compose 5.3.1

Socktainer documents API 1.51 compatibility. The API minimum is not merely a
vendor check: it identifies the capability baseline verified for cdenv's
pinned Bollard adapter. It must not be relaxed globally to admit Socktainer.

The future probe must also confirm that `/version` returns a parseable
three-component server `Version`, a correct `ApiVersion`, and behavior that is
safe when the client requests a newer API.

### Identity

cdenv requires full, canonical identities:

- container IDs are exactly 64 lowercase hexadecimal characters;
- image IDs are `sha256:` followed by 64 lowercase hexadecimal characters;
- Exec IDs are exactly 64 lowercase hexadecimal characters.

Socktainer added Docker-shaped container IDs in
<https://github.com/socktainer/socktainer/pull/213>. That is useful upstream
progress, but container, image, and Exec identities still need to be exercised
through the exact CLI and Bollard paths cdenv uses. Authoritative list and
inspect correlation must agree across restarts and stale resources.

### Builds

Socktainer added build image-ID reporting in
<https://github.com/socktainer/socktainer/pull/421> and refined quiet build
output in <https://github.com/socktainer/socktainer/pull/486>.

Those changes make `docker build --iidfile` more plausible, but do not prove
cdenv's complete build contract. A future run must verify repository and
generated contexts, `.dockerignore`, targets, build arguments, labels, cache
controls, arbitrary accepted build options, the full IID claim, and subsequent
image inspection.

### Archive upload and shell-free provisioning

cdenv provisions its agent by uploading an uncompressed tar archive through
the Docker API. The operation must work in a running shell-free or distroless
container without depending on `/bin/sh`, `mkdir`, `ln`, `test`, `tar`, or
other image tools.

Socktainer implements the archive endpoint, but its running-container and
mounted-path behavior may use guest execution. Upstream also has known archive
semantic defects, including ownership and modification-time loss:
<https://github.com/socktainer/socktainer/issues/514>.

This is a viability gate. Compatibility cannot be claimed if Socktainer cannot
preserve cdenv's files, directories, symlinks, modes, and required ownership
semantics without image-provided tools.

### Exec streaming

Socktainer has added attached Exec, inspection, and resize support. cdenv needs
more than endpoint availability: stdout and stderr must remain binary-clean,
stdin must be bidirectional and propagate EOF, exit status must be
authoritative, and cancellation must not leak an Exec or corrupt a later
stream. PTY resize and signal behavior are also part of interactive SSH.

These properties require an environment-backed test with payloads large enough
to expose framing and buffering faults.

### Compose and networking

Socktainer provides Compose-oriented networks and service-name DNS, but Apple
`container` cannot reproduce every Docker network operation. Upstream documents
network connect and disconnect as successful no-ops, and static container IPs
as unsupported.

A future assessment must verify the exact cdenv Compose commands, labels,
managed dependency set, service DNS, project isolation, replacement behavior,
duplicate-primary rejection, and drift-safe resume. Endpoint existence or a
successful `docker compose up` is insufficient.

### Docker option semantics

Some Docker options have no exact Apple `container` equivalent. Examples
documented by Socktainer include approximated privileged mode, VM-level CPU and
memory differences, fixed network membership, and limited rename behavior.

cdenv must reject unsupported required semantics explicitly. It must not
silently treat an approximation as satisfying a devcontainer request.

## Upstream progress since the initial proposal

Several early concerns have improved and should be retested rather than assumed
to fail:

- Docker-shaped container IDs are implemented.
- Build result image IDs are reported.
- Container rename is implemented for containers that have never started.
- Archive upload is implemented.
- Attached Exec and terminal resize support have advanced.

The remaining question is semantic compatibility with cdenv, not simply route
coverage. Socktainer's own matrix describes partial Docker API compatibility,
and the project continues to change quickly. Any future result must pin a
Socktainer release rather than testing an unspecified latest build.

## Required future investigation

If this work is reopened, split it into independently reviewable stages:

1. Add a named macOS Apple-silicon compatibility harness that records every
   dependency version and fails when it executes zero tests.
2. Run early viability probes for version negotiation, full identities, build
   IID claims, shell-free archive upload, and attached Exec streaming.
3. Only if those probes pass, run complete image, Dockerfile, Feature, and
   Compose workflows through create, up, down, rebuild, rollback, SSH,
   forwarding, lifecycle, and live reporting.
4. Record every operation and invariant in a route-level compatibility matrix,
   with minimal reproductions and upstream or downstream dispositions for each
   gap.
5. Design automatic selection and persistence separately, after endpoint
   compatibility is established.

The current `cargo xtask test-integration` release gate is Linux-only and
requires Docker API 1.55. The Socktainer harness must be a separate,
non-empty macOS entry point; the existing Docker and Linux gates must not be
weakened.

## Reopening criteria

Reopen this investigation when there is supported Apple-silicon macOS hardware
available for a pinned conformance run and either:

- Socktainer advertises the API baseline cdenv requires; or
- there is a concrete proposal for capability-based negotiation that preserves
  all existing Docker behavior and `cdenv-devcontainer-v1` guarantees.

Until then, Socktainer remains an unverified endpoint that advanced users may
select explicitly for experimentation, not a supported cdenv runtime.
