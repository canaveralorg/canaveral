# Canaveral SDK

The one client of the Canaveral API. Every first-party program reaches an
installation through this crate and builds no request of its own. The
[SDK guide](../../docs/core/sdk.md) explains how it behaves and lists its
operations.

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

A method takes the operation's request type, or `Body::raw` with JSON of
your own, and its response reads into the operation's response type with
`value()`. `json()` keeps the body as the API sent it. The
[SDK guide](../../docs/core/sdk.md#use-it) says when to use which.

Two features are off by default:

- `stored-credentials` reads and writes the sign-in state that the first-party
  programs share on disk.
- `testing` adds an API in memory, for the tests of a program that uses the
  SDK.
