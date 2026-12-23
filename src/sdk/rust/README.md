# Canaveral SDK

The one client of the Canaveral API. Every first-party program reaches an
installation through this crate and builds no request of its own.

```no_run
use canaveral_sdk::{
    types::OrganisationPut, ApiOrigin, CanaveralClient, ClientOptions, Credentials, Error, Uuid,
};

async fn create(token: String, owner: Uuid) -> Result<(), Box<dyn std::error::Error>> {
    let origin = ApiOrigin::new("http://127.0.0.1:8080".parse()?)?;
    let client = CanaveralClient::new(ClientOptions::new(origin, Credentials::bearer(token)?))?;

    let id = Uuid::new_v4();
    let body = OrganisationPut {
        first_owner_id: owner,
        name: "Research".into(),
        setup: None,
    };
    let call = client.create_organisation(id, body);
    match call.send().await {
        // The body, read into the operation's type.
        Ok(response) => println!("created {}", response.value()?.value.name),
        // The change may have been made. A retry returns its outcome.
        Err(Error::UncertainMutation(error)) if error.can_retry() => {
            error.retry().await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
```

The address is HTTPS, with the installation's CA certificate, or HTTP on
loopback. The [API reference](../../../docs/api-reference.md) lists every
operation.

## Typed calls and raw bodies

A method takes the operation's request type, or `Body::raw` with JSON of your
own, which is not checked against the type. `value()` reads the response into
the operation's type and lists `unknown_fields`. `json()` keeps the body as
sent. To edit a resource, start from `json()` and send it back with
`Body::raw`, so fields from a newer installation are not dropped.

## Uncertain mutations

A change that was sent without a definite answer, including a 408 or most
5xx, is `Error::UncertainMutation`. It may have been applied. `retry` sends the
same operation ID and body, so it is not applied twice. Receipts last 24
hours. Sign-in, setup and sign-out have none: read the state instead. By
default the client repeats such a mutation once (`ClientOptions`).

## Watches and streams

A stream does its work only while you read it. Drop it to close the
connection. On `watch_resources`, `Relist` means changes may have been
missed: read the lists again. A message can arrive twice after a reconnect,
so compare resource versions.

## Features and platforms

Both features are off by default. `stored-credentials` reads and writes the
sign-in shared by the first-party programs. It is Unix only, and Windows is
not supported. `testing` adds an API in memory for your tests.
