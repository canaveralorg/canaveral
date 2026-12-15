# Domain identity

The Identity owner's types, above Foundation in the owner order of
[ownership](../../docs/core/ownership.md). The crate links only
[`canaveral-domain-foundation`](../canaveral-domain-foundation/README.md), and
`canaveral-domain` re-exports every item at its crate root, so
`canaveral_domain::X` paths are unchanged. The handlers that read and write
Identity records (`apply/identity`, the lease-key checks, `SetupRecord` and
`LeaseCredential`) stay in the domain beside the transaction coordinator.

| Module | Contract |
| --- | --- |
| `resources` | Organisations, projects, their members and keys, setup audits, accounts, sessions, `Actor` and `SetupGrant`, with the JSON the replay goldens hold. |
| `credentials` | `CredentialKind` token formats and their `Verifier`, salted Argon2id `PasswordHash`, and the setup and session lifetime caps. |
| `policy` | `Principal`, `Action`, `Visibility` and `authorise`, the role policy that grants an action on a scope. |
