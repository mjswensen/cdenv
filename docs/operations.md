# cdenv V1 operations guide

cdenv implements only the pinned
[`cdenv-devcontainer-v1`](cdenv-devcontainer-v1-support.md) profile. The support
matrix, not the broader Dev Container specification or a reference CLI, is the
runtime contract. V1 does not launch editors, update itself, use remote Docker,
implement Compose V1, install `sshd`, publish SSH port 22, or promise behavior
outside that profile.

## Supported hosts and exact dependency baseline

Release archives cover Linux x86_64, Linux arm64, and macOS arm64. Complete
automated Docker/OpenSSH/credential suites run on both Linux architectures. A
macOS arm64 archive is released only with a recorded Apple Silicon Docker Desktop
smoke.

| Dependency | Minimum verified V1 baseline |
|---|---:|
| Docker Engine | 29.6.2, API 1.55, local Unix socket |
| Docker CLI | 29.7.1 |
| Docker Compose V2 | 5.3.1 |
| Docker Buildx / BuildKit | 0.36.0 / 0.31.2 when building archives or Dockerfiles |
| OpenSSH client | 10.0p2 |
| Git | required by `create` |

CI runs clean, locked Linux x86_64 and arm64 checkouts against explicit minimum
and pinned Docker/Compose/OpenSSH jobs. Missing dependencies, wrong architectures, missing
fixtures, zero tests, skips, and below-baseline versions fail. Node.js, an editor,
and the reference Dev Container CLI are not runtime or release-suite dependencies.

## Install, root selection, and uninstall

The simplest installation uses the release installer. It detects Linux x86_64,
Linux arm64, and macOS arm64, downloads the matching release archive, verifies
its adjacent SHA-256 checksum, and installs `cdenv` into a writable directory
already present in `PATH`:

```bash
curl -fsSL https://github.com/mjswensen/cdenv/releases/latest/download/install.sh | sh
```

Set `CDENV_VERSION` to install a tagged release, `CDENV_REPOSITORY` to use a
fork, or `CDENV_INSTALL_DIR` to select a destination explicitly. The installer
requires `curl`, `tar`, and a SHA-256 utility (`sha256sum` on Linux or `shasum`
on macOS). It never modifies shell startup files. If no writable directory is
already on `PATH`, it stops and explains how to retry with
`CDENV_INSTALL_DIR`.

For a manual installation, download the archive for the host OS/architecture
together with its adjacent `.sha256`, verify the checksum before extraction,
and install its sole `cdenv` executable on `PATH`. See [release packaging](release-packaging.md)
for artifact identity and checksum details. There is no updater, privileged
helper, or installation-wide daemon.

By default cdenv uses its documented home location. Set `CDENV_HOME` or pass
`--root PATH` to select an absolute private root; `--root` is the explicit
per-command override. Do not share or copy roots between users or installations.
A root contains installation identity, checkout registry/state, private keys,
managed SSH configuration, forwarding control files, explicit credential
permission records, operation logs, and caches. Supervisor control sockets use
a deterministic, workspace-isolated name in the root's owner-only `.s` directory
rather than the longer checkout path. cdenv counts the complete encoded socket
pathname when selecting a root: Linux permits at most 107 bytes and macOS at
most 103 bytes. An unsupported `--root`, `CDENV_HOME`, or default home path fails
before managed state is created and reports the measured limit; select a shorter
root rather than linking or relocating sockets into a shared temporary directory.
The only managed host path outside it is an explicitly consented SSH Include;
the only checkout write is an explicit Feature lock operation.

To uninstall:

1. run `cdenv down <name>` for every entry in `cdenv list`;
2. terminate any foreground `cdenv forward` commands;
3. remove the consented cdenv `Include` line from the user SSH config, if present;
4. remove the installed executable;
5. remove the selected root after retaining any support records desired.

This removes cdenv state and eligible cache/generated-image references. It never
removes a checkout or named volume; remove those separately and deliberately.

## Profile revisions, upgrades, and state migration

The current profile revision is `cdenv-devcontainer-v1`, pinned to the exact
specification/schema revision in the support matrix. Profile semantic changes
require a new profile revision. Releases do not silently reinterpret an active
workspace.

State and protocol schemas are versioned. A newer binary may perform only an
explicitly implemented compatibility migration during a mutating `up`/`rebuild`
path. Unknown, newer, corrupt, or indeterminate state fails closed. `doctor`,
`list`, `status`, and SSH connection never migrate, chmod, regenerate, start, or
repair state as a side effect. Before upgrading, run `down`, retain the root and
checkouts, install the checksum-verified replacement, run `doctor`, then `up`.
Incompatible agent build/protocol/generation mixtures are rejected and repaired
only by an explicit up-style reprovision or rebuild. Downgrades are unsupported
unless that release explicitly recognizes the stored schemas.

## Feature trust, lock policy, and source sanitization

Repository, Dockerfile, Compose, Feature, and lifecycle code is trusted code with
Docker-user authority. Review it before `create`, `up`, `lock`, or `rebuild`.
Access to the Docker daemon, cdenv executable, root, private SSH keys, or supervisor
control paths is privileged; cdenv is not a sandbox against trusted inputs.

An adjacent `devcontainer-lock.json` is frozen when present: every resolved
Feature, digest, integrity value, and dependency must match. Missing, stale,
inconsistent, or corrupt entries fail closed. Only `cdenv lock` creates or changes
the lock; lock creation is an explicit trust-on-first-use decision and is the sole
cdenv command permitted to write the checkout after clone.

Public OCI and unauthenticated HTTPS Features use normal TLS and hostname checks,
bounded redirects/download/decompression, SHA-256 integrity, strict media/layer
selection, and archive path/type containment. Local Features must remain beneath
the selected configuration directory. Credentials in URLs, insecure HTTP, private
Feature authentication, custom TLS bypass, traversal/absolute paths, escaping
links, devices, oversized input, and cross-origin credential forwarding are
rejected. Docker image credentials are not Feature credentials. Effective Compose
models, environment values, registry headers, and substituted secrets are not
persisted or logged.

## Lifecycle, recovery, SSH, and forwarding

One-time lifecycle checkpoints are generation-scoped. Successful command groups
are not repeated; `postStartCommand` follows an actual start and `postAttachCommand`
follows each new SSH transport. A definitely pending operation may retry. A
cancelled/crashed one-time stage left running is indeterminate: preserve the
checkout and named volumes and use `rebuild` rather than editing state. Every ready
generation installs an owner-only `postAttachCommand` manifest, including an
explicit empty manifest when no hook is configured. SSH never treats a missing or
corrupt manifest as an empty hook: the connection fails before session access and
`cdenv up NAME` reprovisions the selected agent, environment, and manifest for a
safe retry. Rebuild installs a distinct manifest for the replacement generation.
Detached lifecycle starts retain a private Docker Exec record and an immutable
agent request bound to the installation, workspace, container, generation,
agent build/protocol, and a fresh random execution identity. Each actual start
uses a separate checkpoint, so `postStartCommand` can repeat after down/up in the
same generation. Credential-enabled children enroll before their hooks run.
`down` and `rebuild` request cancellation only through that matching agent plan.
The live runner terminates its owned child process groups, escalates to kill after
a bounded grace period, and records its final checkpoint before releasing its
lock. The host requires that acknowledgement and an exact successful final
Docker Exec inspection. Persisted PIDs never authorize signaling. Failed,
missing, mismatched, unstarted, legacy active, and unverifiable executions remain
indeterminate. One-time background progress is retained separately from each
runner's identity. If cancellation is acknowledged before the next command group
starts, `down` can succeed and the next `up` resumes the pending suffix in a fresh
execution, skipping completed groups. A command that has already exited
successfully is checkpointed before applying a late cancellation request. A group
cancelled while still running remains indeterminate and requires rebuild.
A restart cannot recreate a missing checkpoint or replace its immutable one-time
plan; concurrent runners cannot share ownership of that generation's progress.
An unconfirmed launch or crashed runner leaves shutdown incomplete even when
`down` stops the managed container. Repeating `down` retains that diagnostic;
`up` refuses to retry uncertain work. After shutdown, explicit `rebuild` creates
a fresh generation without treating the previous execution as successful.
The full credential release suite passed for commit
[`38e45e0`](https://github.com/mjswensen/cdenv/commit/38e45e0d5eb3af9ed04056fd8c16994359a7401d)
in [CI run 43522810912](https://github.com/mjswensen/cdenv/actions/runs/43522810912)
on 2026-11-13. All four combinations of Linux x86_64/arm64 and minimum/pinned
Docker Engine (29.6.2/29.7.1) discovered and passed all eight tests, with no
failures, ignored tests, or filtered tests. The retained credential coverage
artifacts verify active cancellation, repeated starts, unconfirmed-launch and
runner-crash recovery, unrelated-process preservation, and one-time checkpoint
semantics: pending work resumes without replaying its completed prefix, while
active one-time cancellation blocks retry until a new rebuild generation.
Compose replacement
is build-first but not atomic; exact per-service partial evidence is persisted after
post-recreation failure or cancellation. Ordinary `down` stops only the persisted
managed set and does not delete project networks or named volumes.

cdenv asks before adding its exact `Include` to the user SSH configuration.
Declining (`--no-modify-ssh-config`) does not block `cdenv ssh <name>` or
`ssh -F <root>/ssh/config <name>.cdenv`. Each authenticated connection is an
OpenSSH ProxyCommand stdio transport to the provisioned static agent. There is no
network SSH daemon or port 22 publication.

Declared `forwardPorts` use loopback listeners owned by a workspace-scoped
supervisor from successful `up` through `down`. `cdenv forward` is foreground,
all-or-none, ends on Ctrl+C, and rejects listener conflicts. Non-loopback exposure
requires explicit `--bind` and emits a warning because other hosts may connect.
`appPort` is Docker publication and follows the binding recorded in the support
matrix; inspect it separately from cdenv forwarding.

## Host credential permissions (issue 68)

**Implementation status: the opt-in permission, broker, backend, container
integration, and managed lifecycle workflows are implemented.** The workspace
supervisor owns a generation-scoped credential service even with no TCP listeners
or SSH clients. It creates one verified, selected-user Docker Exec to the static
agent and a protocol-only bounded stdio bridge. The agent creates stable
owner-only container Unix endpoints outside the checkout. Production create/up,
managed lifecycle, and SSH paths dispatch the trusted host Git lookup/identity
backends and selected host SSH-agent relay. Issue 78 tracks the remaining
cross-platform authenticated release evidence; configured CI jobs or component
tests are not substitutes for required successful platform observations. See
[ADR 0002](adr/0002-opt-in-host-capabilities.md).

Permissions are independent, off by default, installation/workspace-scoped, and
never derived from `devcontainer.json`, `customizations`, `remoteEnv`, or
advisory `secrets`. The explicit command is noninteractive consent to the named
authority; there is no enable-all default:

```text
cdenv credentials enable NAME git-https [--host HTTPS_ORIGIN ...]
cdenv credentials enable NAME ssh-agent [--socket auto|ABSOLUTE_HOST_SOCKET]
cdenv credentials enable NAME git-identity
cdenv credentials allow NAME git-https HTTPS_ORIGIN ...
cdenv credentials deny NAME git-https HTTPS_ORIGIN ...
cdenv credentials disable NAME [CAPABILITY ...]
cdenv credentials status NAME [--json]
```

Supply several origins after `--host`, or repeat `--host`. `--root` and `CDENV_HOME` retain
their normal precedence. HTTPS origins allow private/intranet servers, DNS/IDNA
names, and bracketed IPv6. The effective port is explicit in stored/displayed
origins, so `https://git.example`, `https://git.example/`, and
`https://git.example:443` name the same grant. Userinfo, wildcard, query, fragment,
non-root path, control characters, and ambiguous shorthand are rejected. Paths
and usernames are future lookup context, not permission scope.

First HTTPS enable for a bound workspace may derive only the original sanitized
HTTPS source origin. SSH/local sources require explicit origins. Re-enabling
without origins does not widen an existing allowlist, even after every origin
has been denied. `allow`/`deny` never enable a disabled capability. Omitted
`--socket` preserves an existing explicit selector; the first omission records
`auto`, not the current environment or a discovered socket. A mutating
reconciliation resolves `auto` from that invocation's `SSH_AUTH_SOCK`; an
explicit selector uses only its recorded absolute path and never falls back.

For a not-yet-created explicit name, stage permission without creating a
checkout/container or running any helper/login operation:

```sh
cdenv credentials enable project git-https --host https://github.com
cdenv credentials enable project ssh-agent
cdenv credentials enable project git-identity
cdenv credentials status project --json  # staged; transport inactive
cdenv create --name project https://github.com/example/project.git
cdenv credentials status project        # bound; transport healthy after readiness
```

The first create provisions and authenticates the generation-scoped bridge before
`onCreateCommand`, so a private dependency fetch can succeed without a prior SSH
connection or failed create. A successful explicitly named clone binds the
staged record before any future container lifecycle stage. Failed clones retain
staged bytes for retry. A later failure retains the checkout. An automatic name
cannot consume a staged grant; if that conflict is discovered after clone, the
checkout is retained and the command fails. Disable the old grants before
explicitly granting capabilities to that retained workspace. A durable binding
receipt left by an interrupted policy write is reported as `binding_pending` and
allows the explicit enable to retry against only that exact workspace.

`credentials ... --json` prints the shared JSON envelope: one top-level
`schemaVersion`, the report fields, and `warnings`. The same report appears as
the `credentials` object in `list --json` and `status --json` without its own
`schemaVersion`; the enclosing document's version covers it.

State lives at `<root>/credentials/NAME.json` (schema 1, mode `0600`), under a
mode-`0700` directory, with a private receipt at
`<root>/workspaces/NAME/credential-binding.json`. Neither is inside the checkout.
Root/installation identity and the workspace receipt prevent transfer to another
root or replacement workspace; copying/restoring directories can invalidate a
binding. Unknown schemas/capabilities, unsafe owners/modes, symlinks, hard links,
and oversized records are rejected, not repaired by credential commands.
Existing workspace and agent schemas are unchanged.

The private wire protocol is version 1 and permits only Git lookup, approved
SSH-agent byte streams, identity metadata, health/cancellation, and lease stop.
Its published limits are 64 KiB per frame, 32 active streams, 64 queued frames,
512 KiB queued payload, four concurrent helper operations, a 5-second handshake,
30-second operation timeout, 60-second idle timeout, and three reconnect attempts
using 100 ms exponential backoff capped at two seconds. Unknown kinds/versions,
wrong scoped identities or revisions, old generations, unsafe endpoints, and
saturation fail closed. Payloads have redacted diagnostics and remain on private
pipes/memory.

When `git-identity` is reconciled, host Git is queried only for `user.name` and
`user.email` from the same trusted neutral configuration context used by HTTPS
lookups. Each missing or invalid field remains independently unavailable. The
closed, bounded metadata snapshot crosses only the authenticated broker identity
operation and is stored in a cdenv-owned mode-`0600` file outside the checkout.
The agent's Git wrapper probes each field in the invocation's original effective
system/global/local/conditional, `GIT_CONFIG_*`, `-c`, and `--config-env` context,
then supplies only absent fields as literal arguments. It does not edit Git files,
copy host configuration, interpret identity as shell, or alter signing and
credential settings. Explicit author/committer environment values retain Git's
normal precedence. Refresh atomically replaces only cdenv metadata; disable
removes only that metadata for later invocations.

Successful stage/enable means **permission saved**, not backend availability.
For an enrolled active generation, enable/allow/deny/disable reconcile the new
monotonic revision through the authenticated supervisor control channel without
rerunning lifecycle hooks or restarting listeners or the container. An active
generation that predates credential enrollment returns nonzero guidance to run
`cdenv up`; it is never repaired by status, doctor, or an SSH invocation.
`status`, `list`, and `doctor` share per-capability configured/bound/active,
transport, and backend facts. A healthy transport is reported separately from
an untested lookup backend. These commands never fetch a token, inspect identity
values, sign, run login, migrate, or start/repair a broker.

Disable without capabilities discards all current grants; selective disable
discards only those capabilities, including their origins/selectors. Deny and
disable persist revocation first, cancel affected pending results, and require
the exact supervisor to acknowledge the durable revision. A pending HTTPS lookup
for a revoked origin returns no credential, and its host helper process group is
killed, so a late helper answer is never released. Active and idle SSH-agent
streams for a revoked grant are closed without stopping unrelated capabilities,
listeners, SSH sessions, jobs, or containers. An old SSH session keeps its
retained socket path, but new requests through it are refused at the host. A
supervisor restart through `cdenv up` re-reads only the durable grants, so it
cannot restore revoked authority. Unknown/mismatched control state or
acknowledgement timeout returns nonzero **revocation unconfirmed** without
signalling any PID; the durable revocation remains. Rerunning `disable` (or the
same `deny`) reconciles the live generation again and reports success only after
acknowledgement. If the verified supervisor is absent, the lifetime lock and
owned-resource checks must prove it stopped before success is reported.

### Delegation and compatibility boundaries

The accepted runtime design delegates to trusted workspace code; it is not a
sandbox against container root, Docker authority, or deliberate exfiltration.
HTTPS tokens necessarily enter container memory and cannot be recalled after
delivery. Revocation likewise cannot undo completed signatures, erase identity
metadata already read by a process, or terminate already authenticated remote
connections. Origin filtering does not restrict where a copied token is used or
which repositories its issuer permits. General SSH-agent access includes broad
signing authority and is neither Git-only nor destination-scoped. A host agent or hardware key may require confirmation for
a signing request; confirm it on the host within the bounded operation deadline.
If the selected agent is missing or has no keys, start/repair that exact agent or
load the intended key on the host, then run an explicit mutating reconciliation.
An `auto` selector is refreshed only from that invocation's `SSH_AUTH_SOCK`;
explicit paths never fall back, and an agent recreated at the same path reconnects.
No host socket is mounted, no key or SSH configuration is copied, and cdenv never
runs `ssh-add` or starts an agent. Author name/email is separately enabled and must
not inherit signing keys/configuration, GPG, or Docker credentials.

The managed HTTPS integration is enrolled for cdenv lifecycle/SSH children and
their descendants in production. It does not cover arbitrary `docker exec`, entrypoints,
other users, or Compose sidecars. A private mode-`0600` fragment outside the
checkout is included by appending to (never replacing) existing `GIT_CONFIG_*`
command-environment entries. For each exact granted origin it resets the effective
helper chain, installs only the static cdenv helper, and enables
`credential.useHttpPath`; ungranted origins retain all native behavior. The
fragment is written when the generation's credential bridge starts. An origin
denied during that generation keeps the managed helper, which the host refuses,
until the bridge next starts; it then reverts to native behavior. Existing
system/global/local/include files remain unchanged. Removing the owned fragment
and enrollment restores underlying behavior for later processes.

Host HTTPS lookup uses the explicit host launch context and runs `git credential
fill` from a canonical neutral, non-repository directory. The environment is
cleared, then only `HOME`, `PATH`, locale, XDG configuration, explicit trusted
Git global/system config paths, DBus/GitHub CLI config, and the GCM credential
store selector are retained. Git repository/config injection variables are not
imported. The actual HTTPS host/port, path, and supplied username travel on
private stdin; fixed arguments contain no credential values. Normal trusted
user/system helpers, includes, and per-URL matching therefore apply. Conditional
`includeIf gitdir`/`onbranch` rules are intentionally not reproduced because a
neutral lookup has no trusted checkout or branch context.

At the container helper boundary, Git's `capability[]=authtype` and
`capability[]=state` advertisements and `wwwauth[]` challenge hints are bounded
and discarded. They do not enable those optional authentication modes or travel
to the host. Actual `authtype`, `state[]`, and other unsupported credential fields
remain rejected; only HTTPS origin, path, and optional username are forwarded.

Lookups are uncached and lookup-only. They permit four concurrent Git processes,
32 KiB each for request and stdout, 8 KiB discarded stderr, and a 30-second
execution deadline followed by at most a two-second termination grace. Timeout,
cancellation, disconnect, or future revocation kills the owned process group and
reaps Git. The private subprocess path writes no operation log and never returns
helper stdout/stderr in diagnostics. Missing Git/helpers, helper failure,
login-required state, incomplete/expired credentials, unsupported fields,
output overflow, timeout, and saturation become typed unavailable outcomes; they
do not tear down unrelated workspace services.

Host lookup sets `GIT_TERMINAL_PROMPT=0`, suppresses Git/SSH askpass, and declares
Git Credential Manager (`GCM_INTERACTIVE=Never`, `GCM_GUI_PROMPT=0`) and GitHub
CLI (`GH_PROMPT_DISABLED=1`) noninteractive modes. These settings cover the
tested helper boundary but cannot prevent arbitrary trusted custom helper code
from launching a GUI. cdenv never intentionally starts browser/OAuth login.
Lookup-only `erase` cannot repair rejected/stale tokens: repair/authenticate on
the host and retry a later lookup. URL userinfo, a one-time clone prompt,
`.netrc`, custom HTTP headers, URL rewriting, and arbitrary provider mechanisms
are not implicitly
portable. Host aliases, `IdentityFile`, `ProxyJump`, `IdentityAgent`, and
`known_hosts` are not portable through the agent protocol and are not automatically
replicated.
Configure destination and host-key trust inside the container; never disable
host-key or TLS verification to work around missing setup.

The release compatibility matrix is deliberately narrower than “all Git
helpers”:

| Surface | Minimum / tested | Evidence |
|---|---|---|
| Host Git | Git 2.39+ standard credential protocol | Real `git credential fill`; controlled shell-helper, trusted include, per-URL/path/account, rotation, expiry, and failure fixtures. |
| Container Git | Git 2.39+ when HTTPS forwarding is used | Static cdenv helper and native-helper isolation tests plus a proper-CA authenticated smart-HTTP fetch/push/stale-token recovery fixture with two paths/accounts and a private submodule; the [clean native baseline](adr/0002-opt-in-host-capabilities.md#remaining-implementation-and-release-evidence) passes these configured scenarios. |
| Host/container OpenSSH | OpenSSH 10.0p2+ client and standard agent protocol | Real OpenSSH host-key-verified transport plus controlled real/fake host agents. |
| Git Credential Manager | Noninteractive environment contract only | Prompt suppression is simulated; no provider/keychain login is claimed. |
| GitHub CLI helper | `GH_PROMPT_DISABLED=1` contract only | Simulated environment verification; no provider login is claimed. |
| macOS Keychain/helper | Not yet verified | Requires the retained Apple-silicon Docker Desktop smoke record. |

A trusted custom helper may still display a GUI despite the declared suppression
variables. Fake agent fixtures cover extension framing, bounds, concurrent
connections, same-path refresh, and cancellation. The packaged credential suite
uses a controlled hostname-valid TLS certificate signed by its private test CA
for real smart-HTTP fetch/push, stale-token recovery, two path/account grants, a
private submodule, native-helper isolation, token rotation, and denied-origin
checks. It also uses a real host `ssh-agent` for an identity-backed signing
operation, same-path socket restart and unavailable-backend recovery. Named
packaged tests also cover explicit/automatic selection refresh, container socket
isolation, and simulated confirmation allow/reject/timeout with recovery and
unrelated-client preservation. Confirmation decisions come from a controlled
protocol proxy; real platform confirmation observations remain separate. The
full native matrix passed these scenarios for commit
[`91e2a4e`](https://github.com/mjswensen/cdenv/commit/91e2a4e0e2515568bee11cf609afbda66bf533c1)
in [CI run 44108221658](https://github.com/mjswensen/cdenv/actions/runs/44108221658)
on 2026-11-17. All four Linux x86_64/arm64 and minimum/pinned Docker Engine
combinations discovered, executed, and passed all ten credential tests in both
ordinary and coverage-instrumented executions, with no failures, ignored tests,
or filtered tests. The traceability fixture records the retained artifacts. The
suite exercises credentials through
create, foreground/detached hooks, postAttach, PTY/non-PTY and concurrent SSH
children, down/up, rebuild, controlled
supervisor-loss recovery, and live revocation that preserves an old SSH session
while removing credential enrollment from a new child. A synchronized revocation
test also denies an origin during a held host-helper lookup, disables SSH-agent
during a held signature, checks that an old client's retained endpoint is
refused, and confirms that supervisor recovery restores no revoked grant and that
an unacknowledged revocation exits nonzero until a retry confirms it. The full
native matrix passed all eleven credential tests, including this one, for commit
[`1a4e6de`](https://github.com/mjswensen/cdenv/commit/1a4e6deab43b83c6a668fc11c9ea6ae4a949e5c8)
in [CI run 47605245320](https://github.com/mjswensen/cdenv/actions/runs/47605245320)
on 2026-12-06, on all four matrix legs in both ordinary and
coverage-instrumented executions. The [ADR](adr/0002-opt-in-host-capabilities.md#current-bounded-surface)
publishes parser and helper limits. The static helper bounds and validates `get`
before opening the private socket; `store` and `erase` are successful no-ops and
unknown operations fail closed.

## Diagnostics, retention, and release evidence

Use `cdenv status <name>` for desired/active/live dimensions and `cdenv doctor`
for independent read-only checks. `doctor --json` emits one versioned support
document. If Docker, Compose, OpenSSH, or Git is missing or unsupported, install
the declared version and rerun; cdenv never substitutes another implementation.
Duplicate labels, external replacement, drift, invalid desired configuration,
and stale control files are reported rather than resolved by selecting arbitrary
resources. Never hand-edit state as a repair.

Ordinary down/up and rebuild retain checkouts and named volumes. cdenv-generated
images and downloaded Feature cache entries become cleanup candidates only after
no verified workspace/lock reference retains them. Stop workspaces first, inspect
labels/references, then remove only unreferenced cdenv-generated images and the
selected root's cache/tmp data. Do not run broad Docker prune as cdenv cleanup.
Removing the root is the final uninstall cleanup and discards recovery evidence.

For automated gates, archive validation, installed Linux smoke, and the boundary
between rebuilt integration binaries and exact release archives, see
[release packaging](release-packaging.md) and the linked workflows.

Before a macOS release, complete and retain the versioned
[Docker Desktop Apple Silicon checklist](smoke/macos-docker-desktop-v1.md). It
records hardware, architecture, OS, Docker Desktop/dependency versions, archive,
checksum, date, and outcome. macOS and editor observations remain recorded smoke
evidence, not automated guarantees; editor notes are never gates.
