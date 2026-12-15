# canaveral-api-gen

Assembles the public OpenAPI contract from `api/root.yaml` and the owner
fragments under `crates/canaverald/src/api/*/api.yaml`, validates it and
writes `api/openapi.yaml` and `api/openapi.json`. It reads only local files and
makes no network request.

```sh
cargo run --locked -p canaveral-api-gen -- write   # regenerate
cargo run --locked -p canaveral-api-gen -- check   # fail on drift
```

See the [API contract](../../docs/core/api-contract.md) for the rules it
enforces.
