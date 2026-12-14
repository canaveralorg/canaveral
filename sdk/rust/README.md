# Canaveral SDK

The one client of the Canaveral API. Every first-party program reaches an
installation through this crate and builds no request of its own. The
[SDK guide](../../docs/core/sdk.md) explains how it behaves and lists its
operations.

```no_run
use canaveral_sdk::{ApiOrigin, CanaveralClient, ClientOptions, Credentials, Error, Uuid};
use serde_json::json;

async fn create(token: String) -> Result<(), Box<dyn std::error::Error>> {
    let origin = ApiOrigin::new("http://127.0.0.1:8080".parse()?)?;
    let client = CanaveralClient::new(ClientOptions::new(origin, Credentials::bearer(token)?))?;

    let id = Uuid::new_v4();
    let call = client.create_organisation(id, json!({"name": "Research"}));
    match call.send().await {
        Ok(response) => println!("version {:?}", response.version),
        // The change may have been made. A retry returns its outcome.
        Err(Error::UncertainMutation(error)) if error.can_retry() => {
            error.retry().await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
```

Two features are off by default:

- `stored-credentials` reads and writes the sign-in state that the first-party
  programs share on disk.
- `testing` adds an API in memory, for the tests of a program that uses the
  SDK.
