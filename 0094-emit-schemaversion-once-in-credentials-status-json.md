---
id: 94
created: 2026-12-05
depends-on: []
---

# Emit schemaVersion once in credentials status JSON

Found while getting CI green for issue 86. Audited against source `1a4e6de` on 2026-12-06.

`cdenv credentials status <name> --json` (and the JSON output of other `credentials` subcommands) prints the `schemaVersion` key twice:

```
{"schemaVersion":1,"schemaVersion":1,"workspace":"…","permission":"bound",…}
```

`render_credentials_application` wraps `CredentialStatusReport` in `SuccessEnvelope` (`crates/cdenv-cli/src/credentials.rs`). The envelope serializes its own `schemaVersion` and then flattens the report, which has its own `schema_version` field (`credentials.rs`, `CredentialStatusReport`). RFC 8259 says object names SHOULD be unique. Parsers differ: some keep the last value, some the first, and strict ones reject the document. Today's tests pass only because both values are `1`.

The same report is nested under `credentials` in `cdenv status` output (`reporting.rs`). There it is not a duplicate, but it repeats the top-level version.

## Done when

- `credentials … --json` emits exactly one top-level `schemaVersion`, taken from the shared JSON envelope, and every other field is unchanged.
- Decide whether the nested credential report in `cdenv status` keeps its own `schemaVersion`, and document the decision in the JSON output contract.
- A test parses `credentials status --json` output and rejects duplicate object keys, so a later flattened payload cannot reintroduce the problem.
