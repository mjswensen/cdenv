# Integration release suites

Run the editor-independent Dev Container profile gate with:

```text
cargo xtask test-integration --suite devcontainer-v1
```

Run the packaged credential-product and standard OpenSSH interoperability gates with:

```text
CDENV_CREDENTIAL_TEST_BINARY=/path/to/packaged/cdenv cargo xtask test-integration --suite credentials
cargo xtask test-integration --suite openssh
```

The credential binary must contain both checksum-verified static agents and pass
`__validate-artifacts`; a development binary is rejected. The commands require
Linux x86_64 or arm64, Docker Engine 29.6.2/API 1.55, Docker CLI 29.7.1,
Compose V2 5.3.1, and OpenSSH 10.0p2 or newer. CI also declares
`CDENV_INTEGRATION_ARCH`; an unsupported or mismatched runner fails. Missing or
below-baseline dependencies, unknown suites, missing required fixtures, zero
discovered tests, ignored tests, or a discrepancy between discovered and passed
counts fail the gate. Native Linux CI uses its ordinary temporary directory. A
nested development container may set `CDENV_INTEGRATION_SHARED_TMP` only to an
absolute directory that exists at the same path for both that container and the
Docker daemon; absence of such a bind is a failed local prerequisite, not a
skip. The suite runs in release mode and does not require Node.js, an editor, or
the reference Dev Container CLI.

The gate runs the focused `cdenv-devcontainer` and `cdenv-cli` regression tests,
then the black-box tests in `tests/devcontainer_v1.rs`. The named credential
suite drives proper-CA authenticated smart-HTTP fetch/push, stale-token recovery,
two path/account credentials, a private submodule, native-helper isolation, token
rotation and origin denial, plus staged enable/create, first and detached hooks,
PTY/non-PTY real forwarded-agent signing, same-path agent restart,
unavailable-backend recovery, explicit and automatic agent selection and refresh,
container-supplied socket isolation, simulated confirmation allow/reject/bounded
timeout with recovery and concurrent-client preservation, concurrent SSH children, down/up/rebuild,
unconfirmed lifecycle launches, controlled runner-crash recovery with unrelated
process preservation, generation-owned one-time progress and pending retries
without prefix replay, controlled supervisor-loss recovery, and live
revocation with old-session/new-child isolation. A synchronized revocation test
holds a host-helper lookup and a confirmation-pending signature with checkout
markers, then denies the origin and disables SSH-agent mid-operation. It checks
that no credential or signature is released, the helper is cancelled, the old
client's retained endpoint is refused while other capabilities keep working,
supervisor recovery restores no revoked grant and returns a denied origin to
container-native Git configuration, and an unacknowledged revocation of a stopped
supervisor exits nonzero until a repeated disable confirms it. All of this runs
through the packaged executable. It rejects an empty or partially skipped run. Its
`fixtures/credential-coverage.json` record distinguishes integrated evidence,
component evidence, and requirements still blocked on authenticated TLS/macOS
observations. Base-image pulls are limited to the fixture-declared Debian,
Alpine, and official `buildpack-deps:trixie` Git-client images. Feature network tests
use controlled fixture servers in focused component tests; normal fixture
parsing is offline.

`fixtures/devcontainer-v1-coverage.json` maps every Section 17.5 support-matrix
row and security promise to release-gate coverage. The editor-server simulator
is a repository-owned protocol fixture rather than an editor dependency.

The confirmation fixture is a host-owned protocol proxy over a real OpenSSH
agent. It simulates allow, reject, and pending decisions; allowed signatures are
cryptographically verified. The packaged test uses the production 30-second
operation deadline and an outer process deadline, and exercises another signing
client plus an unrelated SSH session while confirmation is pending. It does not
establish platform UI or hardware-key confirmation behavior (issue 91).
