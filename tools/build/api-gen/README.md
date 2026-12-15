# canaveral-api-gen

Assembles the public OpenAPI contract from `src/core/api/root.yaml` and the owner
fragments `api/<owner>.yaml`, validates it and
writes `src/core/api/openapi.yaml` and `src/core/api/openapi.json`. It reads only local files and
makes no network request.

```sh
cargo run --locked -p canaveral-api-gen -- write   # regenerate
cargo run --locked -p canaveral-api-gen -- check   # fail on drift
```

See the [API contract](../../../docs/api-contract.md) for the rules it
enforces.
